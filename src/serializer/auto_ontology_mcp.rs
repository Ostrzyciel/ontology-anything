//! Arguments for auto-ontology-mcp's tools, one object per call: `entities` ->
//! `define_entity`, `records` -> `add_records`, `concepts` -> `save_concept`,
//! `passages` + `source` -> `save_passages`, `glossary` -> `save_glossary`.
//! `tests/aom_contract.rs` validates them against the tool schemas copied from
//! auto-ontology-mcp (`tests/fixtures/aom/`); bump [`CONTRACT_VERSION`] when the
//! shape changes.
//!
//! Since 1.4 a superseded or retracted fact carries its status: records `_status` and
//! `_retracted_reason`, `save_concept` relations `status` and `retracted_reason`.
//!
//! Since 1.5 (auto-ontology-mcp AOM-231) every superseded or retracted version is a row of
//! its own with its own `_valid_from` / `_valid_until`, sent after the current records of
//! its batch, and names the current record of its key as a portable
//! `_superseded_by: {"keys": {...}}` (see `Successors`). The store matches a record's
//! keys to the current row and puts a record that states a retired `_status` only on a
//! retired row with the same values, or on a new one, never on the current row. So every
//! `on_conflict` mode sends the versions: `skip` leaves a version the store already holds
//! as it is and `error` refuses it like any other existing record. An older value sent as
//! a current record comes back from `trilogy ingest` in `stale_facts` instead of
//! overwriting the newer one.
//!
//! Since 1.6 (auto-ontology-mcp AOM-239) a Markdown note in the user's Obsidian vault
//! names its vault path as `source.original` with `source.kind: note`, so the store's
//! `index_vault` reports it as `already_modeled` instead of indexing it a second time.
//! Its passages follow `index_vault`'s sections (one per heading, `line N` or
//! `lines A-B`) and its links are `links_to` relations, as `index_vault` writes them.

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tracing::{debug, warn};
use unicode_normalization::UnicodeNormalization;

use crate::ir::temporal::{self, DayMonthOrder};
use crate::ir::{Entity, FactStatus, OntologyIR, Relation};

use super::stream::Items;
use crate::pipeline::resolver::to_snake_case;

/// The consumer this output is written for, stated in `meta.contract`.
pub const CONTRACT: &str = "auto-ontology-mcp";
/// Version of the tool-argument contract, stated in `meta.contract_version`.
pub const CONTRACT_VERSION: &str = "1.6";

/// One line a downstream store can keep with a record: where the fact comes from and
/// what accepted it.
fn lineage_note(l: &crate::ir::FactLineage) -> String {
    format!(
        "lineage: accepted_by={}; strategy={}; models={}; source_blake3={}",
        l.accepted_by,
        l.strategy,
        l.models.join(","),
        l.source_blake3
    )
}

/// auto-ontology-mcp's `to_ident`: camelCase split, anything but ASCII letters and
/// digits to `_`, lowercase, a leading digit prefixed with `t_`, at most `max` chars.
/// Names with no ASCII left (`이름`) get `<fallback>_<hash>`.
fn ident(name: &str, fallback: &str, max: usize) -> String {
    let mut spaced = String::with_capacity(name.len() + 4);
    let mut prev_lower_digit = false;
    for c in name.trim().chars() {
        if c.is_ascii_uppercase() && prev_lower_digit {
            spaced.push(' ');
        }
        prev_lower_digit = c.is_ascii_lowercase() || c.is_ascii_digit();
        spaced.push(c);
    }
    let mut out = String::with_capacity(spaced.len());
    for c in spaced.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let mut out = out.trim_matches('_').to_string();
    if out.is_empty() {
        let h = blake3::hash(name.as_bytes()).to_hex();
        out = format!("{fallback}_{}", &h[..8]);
    }
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out = format!("t_{out}");
    }
    out.truncate(max);
    out.trim_end_matches('_').to_string()
}

/// Column name auto-ontology-mcp accepts: snake_case ASCII, never `id` or `_*`.
fn column_name(prop: &str) -> String {
    match ident(prop, "col", 63).as_str() {
        "id" => "external_id".to_string(),
        other => other.to_string(),
    }
}

/// Validate and normalize a temporal metadata value to match auto-ontology-mcp's
/// `_coerce_temporal()` rules:
/// - 4-digit year integer (`1000..=9999`) or string (`"2020"`) -> `"YYYY"`
/// - year-month `YYYY-M`/`YYYY-MM` (`-`/`/`/`.` separators, month `1..=12`) -> `"YYYY-MM"`
/// - calendar date `YYYY-M-D`/`YYYY-MM-DD` (`-`/`/`/`.` separators) -> `"YYYY-MM-DD"`
/// - ISO 8601 timestamp (`YYYY-MM-DDTHH:MM...` or `YYYY-MM-DD HH:MM...`, with range checks)
///
/// The reading itself is [`temporal::read_value`], shared with extraction and validation.
///
/// Rejects `null`, empty/whitespace strings, booleans, floats, arrays/objects, out-of-range
/// calendar dates/times, and non-date strings such as `"present"` or `"not-a-date"`.
pub(crate) fn normalize_temporal(value: &Value) -> Option<String> {
    temporal::read_value(value, true, DayMonthOrder::Unknown).ok()
}

/// Normalizes a temporal value to an inclusive start date (`YYYY-MM-DD`).
/// `YYYY` -> `YYYY-01-01`, `YYYY-MM` -> `YYYY-MM-01`, timestamps -> date prefix.
pub(crate) fn temporal_start_bound(value: &Value) -> Option<String> {
    let norm = normalize_temporal(value)?;
    if norm.len() == 4 {
        Some(format!("{norm}-01-01"))
    } else if norm.len() == 7 {
        Some(format!("{norm}-01"))
    } else if norm.len() >= 10 {
        Some(norm[..10].to_string())
    } else {
        None
    }
}

/// Normalizes a temporal value to an end date (`YYYY-MM-DD`).
/// `YYYY` -> `YYYY-12-31`, `YYYY-MM` -> `YYYY-MM-<last_day>`, timestamps -> date prefix.
pub(crate) fn temporal_end_bound(value: &Value) -> Option<String> {
    let norm = normalize_temporal(value)?;
    if norm.len() == 4 {
        Some(format!("{norm}-12-31"))
    } else if norm.len() == 7 {
        let year = norm[..4].parse::<i32>().ok()?;
        let month = norm[5..7].parse::<u32>().ok()?;
        let last = temporal::month_last_day(year, month);
        Some(format!("{norm}-{last:02}"))
    } else if norm.len() >= 10 {
        Some(norm[..10].to_string())
    } else {
        None
    }
}

fn has_nonempty_prop(props: &BTreeMap<String, Value>, key: &str) -> bool {
    props
        .get(key)
        .is_some_and(|v| !v.is_null() && v.as_str().map(|s| !s.trim().is_empty()).unwrap_or(true))
}

/// True when two relations competing for the same cardinality slot have overlapping
/// validity intervals:
/// - (a) Neither has `valid_until`: both are active/open-ended -> conflict.
/// - (b) One has `valid_until` and the other has neither `valid_from` nor `valid_until`:
///   past fact vs current fact -> non-conflict.
/// - (c) Otherwise compare normalized start/end bounds (`YYYY`, `YYYY-MM`, fullwidth
///   digits and `-`/`/`/`.`, single-digit month/day); `valid_until <= valid_from` is
///   non-overlapping, overlapping intervals conflict.
pub(crate) fn relations_temporally_conflict(
    a: &BTreeMap<String, Value>,
    b: &BTreeMap<String, Value>,
) -> bool {
    let a_has_until = has_nonempty_prop(a, "valid_until");
    let b_has_until = has_nonempty_prop(b, "valid_until");
    if !a_has_until && !b_has_until {
        return true;
    }

    let a_from = a.get("valid_from").and_then(temporal_start_bound);
    let a_until = a.get("valid_until").and_then(temporal_end_bound);
    let b_from = b.get("valid_from").and_then(temporal_start_bound);
    let b_until = b.get("valid_until").and_then(temporal_end_bound);

    if (a_has_until && !b_has_until && b_from.is_none())
        || (b_has_until && !a_has_until && a_from.is_none())
    {
        return false;
    }

    if (a_has_until && a_until.is_none()) || (b_has_until && b_until.is_none()) {
        return false;
    }

    if let (Some(au), Some(bf)) = (a_until.as_deref(), b_from.as_deref()) {
        if au <= bf {
            return false;
        }
    }
    if let (Some(bu), Some(af)) = (b_until.as_deref(), a_from.as_deref()) {
        if bu <= af {
            return false;
        }
    }
    true
}

/// A key value in one form across documents: Unicode NFKC, whitespace collapsed.
fn canonical_key_value(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(
            s.nfkc()
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        ),
        other => other.clone(),
    }
}

/// Passage kinds auto-ontology-mcp knows; verbatim kinds (`excerpt`, `source`, `ocr`,
/// `transcript`) are quotes.
fn passage_kind(kind: &str) -> &'static str {
    match kind {
        "summary" => "summary",
        "note" => "note",
        _ => "quote",
    }
}

fn map_column_type(raw: &str) -> String {
    if raw.starts_with("ref:") {
        return raw.to_string();
    }
    match raw.to_lowercase().as_str() {
        "integer" | "int" => "integer".to_string(),
        "number" | "float" => "number".to_string(),
        "date" => "date".to_string(),
        "datetime" => "datetime".to_string(),
        "boolean" | "bool" => "boolean".to_string(),
        _ => "text".to_string(),
    }
}

fn to_display_name(snake: &str) -> String {
    snake
        .split('_')
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn pluralize_table(name: &str) -> String {
    let base = ident(name, "entity", 60);
    if base.ends_with("ss") || base.ends_with('x') || base.ends_with("ch") || base.ends_with("sh") {
        format!("{base}es")
    } else if base.ends_with('s') {
        base
    } else if base.len() >= 2
        && base.ends_with('y')
        && !matches!(
            base.as_bytes()[base.len() - 2],
            b'a' | b'e' | b'i' | b'o' | b'u'
        )
    {
        format!("{}ies", &base[..base.len() - 1])
    } else {
        format!("{base}s")
    }
}

/// Only evidence that was not rejected by the verifier is carried into MCP records.
/// Grounded strategies mark every emitted quote `verified: true`; legacy strategies leave it unset.
fn verified_evidence(p: &crate::ir::Provenance) -> Option<&str> {
    if p.verified == Some(false) {
        return None;
    }
    p.evidence.as_deref()
}

fn is_iso_calendar_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

fn observed_string_type(v: &Value, s: &str) -> &'static str {
    if is_iso_calendar_date(s) {
        return "date";
    }
    let b = s.as_bytes();
    if b.len() > 11
        && s.is_ascii()
        && s == s.trim()
        && is_iso_calendar_date(&s[..10])
        && matches!(b[10], b'T' | b' ')
        && !s[11..].starts_with(' ')
        && normalize_temporal(v).is_some_and(|norm| norm.len() > 10)
    {
        return "datetime";
    }
    "text"
}

/// Snake-case column type of a property value seen without a schema definition.
fn observed_type(values: &[&Value]) -> &'static str {
    let mut t: Option<&'static str> = None;
    for v in values {
        let x = match v {
            Value::Null => continue,
            Value::Bool(_) => "boolean",
            Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
            Value::Number(_) => "number",
            Value::String(s) => observed_string_type(v, s),
            _ => "text",
        };
        t = Some(match (t, x) {
            (None, x) => x,
            (Some(a), b) if a == b => a,
            (Some("integer"), "number") | (Some("number"), "integer") => "number",
            (Some("date"), "datetime") | (Some("datetime"), "date") => "datetime",
            _ => "text",
        });
    }
    t.unwrap_or("text")
}

/// Table and column names auto-ontology-mcp gets for one entity type: what
/// `define_entity` creates and what `property_graph` states under `auto_ontology_mcp`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct StoreNames {
    /// The entity type's name.
    #[serde(skip)]
    pub entity_type: String,
    pub table: String,
    /// Property name -> column name, for every schema property and every property seen
    /// on a record of this type.
    pub columns: BTreeMap<String, String>,
    /// Properties in column order (schema first, then observed), for `define_entity`.
    #[serde(skip)]
    pub order: Vec<String>,
}

/// Store names for every type that gets a `define_entity`: schema types first (in
/// schema order), then types seen only in the extraction (hybrid and auto modes).
/// Both `auto_ontology_mcp` and `property_graph` call this, so the names agree.
pub fn store_names(ir: &OntologyIR) -> Vec<StoreNames> {
    let mut seen: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for ent in &ir.entities {
        let slot = seen.entry(ent.entity_type.as_str()).or_default();
        for k in ent.properties.keys() {
            slot.insert(k.as_str());
        }
    }
    let mut type_order: Vec<&str> = ir
        .schema
        .entity_types
        .iter()
        .map(|t| t.name.as_str())
        .collect();
    for t in seen.keys() {
        if !type_order.contains(t) {
            type_order.push(t);
        }
    }
    type_order
        .into_iter()
        .map(|type_name| {
            let mut order: Vec<String> = Vec::new();
            if let Some(et) = ir.schema.entity_types.iter().find(|t| t.name == type_name) {
                order.extend(et.properties.keys().cloned());
            }
            for p in seen.get(type_name).into_iter().flatten() {
                if !order.iter().any(|o| o == p) {
                    order.push(p.to_string());
                }
            }
            StoreNames {
                entity_type: type_name.to_string(),
                table: pluralize_table(type_name),
                columns: order.iter().map(|p| (p.clone(), column_name(p))).collect(),
                order,
            }
        })
        .collect()
}

/// The name auto-ontology-mcp gives a multi-column key (`lines(a, b) → pairs(x, y)`):
/// the schema's `key_name` when the reader kept the source's, else one made from the
/// store tables [`store_names`] gives both ends. `None` for a relation of one column.
pub fn relation_key_name(
    rt: &crate::schema::RelationTypeDef,
    names: &[StoreNames],
) -> Option<String> {
    if rt.key_columns.is_empty() {
        return None;
    }
    if let Some(n) = rt.key_name.as_deref().filter(|n| !n.trim().is_empty()) {
        return Some(n.to_string());
    }
    let table = |ty: &str| {
        names
            .iter()
            .find(|n| n.entity_type == ty)
            .map(|n| n.table.clone())
            .unwrap_or_else(|| pluralize_table(ty))
    };
    Some(crate::schema::key_name(
        &table(&rt.source),
        &table(&rt.target),
        &rt.key_columns,
    ))
}

/// The snake_case verb auto-ontology-mcp accepts for a relation name (2 to 41 chars).
pub(crate) fn relation_verb(name: &str) -> String {
    let verb = ident(name, "rel", 41);
    if verb.len() < 2 {
        format!("{verb}_rel")
    } else {
        verb
    }
}

/// Description of a type-level relation saved between entity Terms; the schema reader
/// (`src/schema/aom.rs`) takes the relation type's exact name back from it.
pub const RELATION_TYPE_PREFIX: &str = "Relation type ";

/// Heading of the body section that keeps a type's declared IRIs on its entity Term.
pub const ONTOLOGY_HEADING: &str = "## Ontology";

/// `save_concept` arguments that keep the schema on the entity Terms `define_entity`
/// created: each relation type as a relation from its source type to its target type,
/// `subclass_of` as `is_a`, `disjoint_with` as `disjoint_with`, and the IRIs the user
/// declared in the body.
fn type_concepts(ir: &OntologyIR) -> Vec<Value> {
    let schema = &ir.schema;
    let mut out = Vec::new();
    for et in &schema.entity_types {
        if et.name.trim().is_empty() {
            continue;
        }
        let mut relations: Vec<Value> = Vec::new();
        if let Some(parent) = et
            .subclass_of
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            relations.push(json!({
                "relation": "is_a",
                "target": parent,
                "description": format!("{} is a subtype of {}", et.name, parent)
            }));
        }
        for other in et
            .disjoint_with
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            relations.push(json!({
                "relation": "disjoint_with",
                "target": other,
                "description": format!("No {} is also a {}", et.name, other)
            }));
        }
        for rt in schema.relation_types.iter().filter(|r| r.source == et.name) {
            let target = rt.target.trim();
            if rt.name.trim().is_empty() || target.is_empty() {
                continue;
            }
            let verb = relation_verb(&rt.name);
            if verb.trim().is_empty() {
                continue;
            }
            relations.push(json!({
                "relation": verb,
                "target": target,
                "description": format!(
                    "{RELATION_TYPE_PREFIX}{} from {} to {}",
                    rt.name, rt.source, target
                )
            }));
        }
        let user_iri = et
            .iri
            .as_ref()
            .filter(|_| et.iri_source != Some(crate::schema::IriSource::Builtin));
        let mut lines: Vec<String> = Vec::new();
        if let Some(iri) = user_iri {
            lines.push(format!("- IRI: {iri}"));
        }
        for s in &et.same_as {
            lines.push(format!("- Same as: {s}"));
        }
        if relations.is_empty() && lines.is_empty() {
            continue;
        }
        let mut c = json!({
            "name": et.name,
            "description": et
                .description
                .clone()
                .unwrap_or_else(|| format!("{} entity", et.name)),
            "relations": relations
        });
        if !lines.is_empty() {
            c["body"] = json!(format!("{ONTOLOGY_HEADING}\n{}", lines.join("\n")));
        }
        out.push(c);
    }
    out
}

/// The entity type a relation type starts from when it names one of the schema's types:
/// `None` for a relation from any type (`*`), which has no entity Term to ride on.
fn relation_source_owner<'a>(
    schema: &'a crate::schema::OntologySchema,
    rt: &crate::schema::RelationTypeDef,
) -> Option<&'a str> {
    let source = rt.source.trim();
    if source == "*" {
        return None;
    }
    schema
        .entity_types
        .iter()
        .find(|e| e.name == source)
        .map(|e| e.name.as_str())
}

/// The entity type whose `define_entity.ontology.constraints` carries relation rule `c`
/// as given: a `symmetric`, `transitive`, `inverse_of`, `reflexive`, `irreflexive`,
/// `asymmetric` or `property_chain` rule rides on its relation's source type (as a
/// `foreign_key` does), so `--schema` reads it back. `None` for any other rule, or a
/// relation whose source is any type (`*`).
fn relation_rule_owner<'a>(
    schema: &'a crate::schema::OntologySchema,
    c: &crate::schema::SchemaConstraint,
) -> Option<&'a str> {
    use crate::schema::ConstraintKind;
    if !matches!(
        ConstraintKind::parse(&c.kind),
        Some(
            ConstraintKind::Symmetric
                | ConstraintKind::Transitive
                | ConstraintKind::InverseOf
                | ConstraintKind::Reflexive
                | ConstraintKind::Irreflexive
                | ConstraintKind::Asymmetric
                | ConstraintKind::PropertyChain
        )
    ) {
        return None;
    }
    let rt = schema
        .relation_types
        .iter()
        .find(|r| r.name == c.target.trim())?;
    relation_source_owner(schema, rt)
}

/// The IRI the user declared on a relation type (not one a builtin vocabulary filled in).
fn relation_user_iri(rt: &crate::schema::RelationTypeDef) -> Option<&str> {
    rt.iri
        .as_deref()
        .filter(|_| rt.iri_source != Some(crate::schema::IriSource::Builtin))
}

/// `{kind: "relation_type", target, params}` for a relation type from a concrete entity
/// type that declares an `iri`, `same_as`, `subclass_of` or `disjoint_with`: the store keeps
/// the source Term's ontology constraints as given, so `--schema` puts them back on the
/// relation type (`src/schema/aom.rs`). `None` when it declares none of them.
fn relation_type_entry(rt: &crate::schema::RelationTypeDef) -> Option<Value> {
    let mut params = Map::new();
    if let Some(iri) = relation_user_iri(rt) {
        params.insert("iri".into(), json!(iri));
    }
    if !rt.same_as.is_empty() {
        params.insert("same_as".into(), json!(rt.same_as));
    }
    if let Some(p) = rt.subclass_of.as_deref().filter(|p| !p.trim().is_empty()) {
        params.insert("subclass_of".into(), json!(p));
    }
    if !rt.disjoint_with.is_empty() {
        params.insert("disjoint_with".into(), json!(rt.disjoint_with));
    }
    if params.is_empty() {
        return None;
    }
    Some(json!({"kind": "relation_type", "target": rt.name, "params": params}))
}

/// One warning per kind of schema rule the store cannot keep, with its count and targets.
fn store_loss_warnings(ir: &OntologyIR) -> Vec<String> {
    let schema = &ir.schema;
    let entity_names: BTreeSet<&str> = schema
        .entity_types
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    let mut kinds: Vec<(&str, Vec<String>)> = Vec::new();
    let card: Vec<String> = schema
        .relation_types
        .iter()
        .filter_map(|r| r.cardinality.as_ref().map(|c| format!("{} {c}", r.name)))
        .collect();
    kinds.push(("cardinality", card));
    // Entity-level and column-level constraints are now preserved in `define_entity.ontology`
    // and `define_entity.columns[].constraints`; only relation-targeted constraints are lost.
    kinds.push((
        "constraints",
        schema
            .constraints
            .iter()
            .filter(|c| {
                let (ty, _) = c.split_target();
                !entity_names.contains(ty) && relation_rule_owner(schema, c).is_none()
            })
            .map(|c| format!("{} {}", c.kind, c.target))
            .collect(),
    ));
    kinds.push((
        "relation properties",
        schema
            .relation_types
            .iter()
            .flat_map(|r| r.properties.keys().map(move |p| format!("{}.{p}", r.name)))
            .collect(),
    ));
    // A relation type from a concrete entity type keeps these on its source Term
    // (`kind: "relation_type"`); one from any type (`*`) has no Term to keep them on.
    let mut rel_terms: Vec<String> = Vec::new();
    for r in schema
        .relation_types
        .iter()
        .filter(|r| relation_source_owner(schema, r).is_none())
    {
        if let Some(iri) = relation_user_iri(r) {
            rel_terms.push(format!("{} iri {iri}", r.name));
        }
        for s in &r.same_as {
            rel_terms.push(format!("{} same_as {s}", r.name));
        }
        if let Some(p) = &r.subclass_of {
            rel_terms.push(format!("{} subclass_of {p}", r.name));
        }
        for d in &r.disjoint_with {
            rel_terms.push(format!("{} disjoint_with {d}", r.name));
        }
    }
    kinds.push((
        "relation type iri, same_as, subclass_of and disjoint_with",
        rel_terms,
    ));
    let wildcard_sources: Vec<String> = schema
        .relation_types
        .iter()
        .filter(|r| r.source.trim() == "*")
        .map(|r| format!("{} * -> {}", r.name, r.target))
        .collect();
    kinds.push(("wildcard-source relation types", wildcard_sources));
    // No tool in the pinned argument schemas (`tests/fixtures/aom/tool_schemas.json`) takes a
    // saved SQL query: `define_entity` has no `sql_attributes` and no tool takes
    // `example_queries`. They stay in `property_graph`'s `schema.saved_queries`.
    let saved: Vec<String> = schema
        .saved_queries
        .iter()
        .map(|q| match &q.term {
            Some(t) => format!("{t}.{} ({}) {}", q.name, q.source, q.fingerprint),
            None => format!("{} ({}) {}", q.name, q.source, q.fingerprint),
        })
        .collect();
    if !saved.is_empty() {
        warn!(
            saved_queries = saved.len(),
            "auto_ontology_mcp: no tool argument takes saved queries; listed in meta.warnings"
        );
    }
    kinds.push(("saved queries", saved));
    kinds
        .into_iter()
        .filter(|(_, items)| !items.is_empty())
        .map(|(kind, items)| {
            format!(
                "auto_ontology_mcp: the store keeps no {kind} ({}): {}",
                items.len(),
                items.join("; ")
            )
        })
        .collect()
}

/// The line prefix auto-ontology-mcp's `ingest_ontology_anything` copies from
/// `meta.warnings` into its reply's `warnings` (AOM-308, `trilogy._store_loss_warnings`).
/// Every line this output writes with it is something the store did not receive.
pub const STORE_LOSS_PREFIX: &str = "auto_ontology_mcp:";

/// How many prefixed lines auto-ontology-mcp copies; it drops the rest.
pub const STORE_LOSS_MAX_LINES: usize = 20;

/// How many characters of each prefixed line auto-ontology-mcp keeps.
pub const STORE_LOSS_MAX_CHARS: usize = 500;

/// Keeps the store-loss lines within what auto-ontology-mcp copies: past
/// [`STORE_LOSS_MAX_LINES`], the first 19 stay and the rest fold into one last line that
/// names each folded line's head, so none is dropped without a trace.
pub fn fold_store_loss_lines(lines: Vec<String>) -> Vec<String> {
    if lines.len() <= STORE_LOSS_MAX_LINES {
        debug!(
            lines = lines.len(),
            "auto_ontology_mcp: store-loss lines fit the store's 20-line limit"
        );
        return lines;
    }
    let keep = STORE_LOSS_MAX_LINES - 1;
    let rest = &lines[keep..];
    warn!(
        lines = lines.len(),
        folded = rest.len(),
        "auto_ontology_mcp: store-loss lines folded to fit the store's 20-line limit"
    );
    // The head of each folded line: what was lost, up to its `(count)`.
    let heads: Vec<&str> = rest
        .iter()
        .map(|l| {
            let body = l.strip_prefix(STORE_LOSS_PREFIX).unwrap_or(l).trim();
            body.find(" (").map_or(body, |i| &body[..i])
        })
        .collect();
    let mut folded = format!(
        "{STORE_LOSS_PREFIX} {} more store-loss line(s): {}",
        rest.len(),
        heads.join("; ")
    );
    if folded.chars().count() > STORE_LOSS_MAX_CHARS {
        folded = folded
            .chars()
            .take(STORE_LOSS_MAX_CHARS - 4)
            .collect::<String>()
            + " ...";
    }
    let mut out = lines[..keep].to_vec();
    out.push(folded);
    out
}

/// Batch-level options for `auto_ontology_mcp` `records[]` (`add_records`) serialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AomSerializeOptions {
    pub on_conflict: crate::schema::AomOnConflict,
    pub create_missing_refs: bool,
}

impl Default for AomSerializeOptions {
    fn default() -> Self {
        Self {
            on_conflict: crate::schema::AomOnConflict::Update,
            create_missing_refs: true,
        }
    }
}

/// A record's key as the store matches it (`lower(trim(...))` on text), or `None` when a
/// key column is missing (the store then inserts a new row).
fn record_key(row: &Map<String, Value>, keys: &[String]) -> Option<Vec<String>> {
    if keys.is_empty() {
        return None;
    }
    keys.iter()
        .map(|k| match row.get(k) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.trim().to_lowercase()),
            Some(v) => Some(v.to_string()),
        })
        .collect()
}

/// The current record of each key met so far in one type's `add_records` rows, which
/// come in [`version_order`]. Every superseded or retracted version is a row of its own
/// with its `_status`, `_retracted_reason`, `_valid_from` and `_valid_until`; when a
/// current record shares its key, the version also names it as
/// `_superseded_by: {"keys": {...}}`, which the store resolves after the whole batch is
/// written.
#[derive(Default)]
struct Successors(HashMap<Vec<String>, Map<String, Value>>);

impl Successors {
    /// Keeps `row`'s key values when it is current; names its successor when it is a
    /// retired version whose key a current record has. True when it named one.
    fn link(
        &mut self,
        row: &mut Map<String, Value>,
        status: Option<FactStatus>,
        keys: &[String],
    ) -> bool {
        match (status, record_key(row, keys)) {
            (None, Some(key)) => {
                self.0.entry(key).or_insert_with(|| {
                    keys.iter()
                        .filter_map(|k| row.get(k).map(|v| (k.clone(), v.clone())))
                        .collect()
                });
                false
            }
            (Some(_), Some(key)) => match self.0.get(&key) {
                Some(cur) => {
                    row.insert("_superseded_by".into(), json!({ "keys": cur }));
                    true
                }
                None => false,
            },
            _ => false,
        }
    }
}

/// The order of one type's records, as indices into `statuses`: current records first,
/// then superseded and retracted versions, each in source order. auto-ontology-mcp's
/// `trilogy ingest` chunks records the same way (`_record_chunks`), so a retired row's
/// `_superseded_by` finds its successor already stored.
fn version_order(statuses: &[Option<FactStatus>]) -> Vec<usize> {
    let (mut out, mut retired): (Vec<usize>, Vec<usize>) =
        (0..statuses.len()).partition(|&i| statuses[i].is_none());
    out.append(&mut retired);
    out
}

/// The IR entity indices of `of_type` in the order their records appear in the
/// `add_records` batch, for the loss report.
pub(crate) fn record_order(ir: &OntologyIR, of_type: &[usize]) -> Vec<usize> {
    let statuses: Vec<Option<FactStatus>> =
        of_type.iter().map(|&i| ir.entities[i].status).collect();
    version_order(&statuses)
        .into_iter()
        .map(|i| of_type[i])
        .collect()
}

/// `valid_from` and `valid_until` of a fact that are set, each with its normalized text
/// (`None` when it cannot be read as a time).
fn temporal_props(
    props: &BTreeMap<String, Value>,
) -> impl Iterator<Item = (&'static str, &Value, Option<String>)> {
    ["valid_from", "valid_until"]
        .into_iter()
        .filter_map(move |p| {
            props
                .get(p)
                .filter(|v| !v.is_null())
                .map(|v| (p, v, normalize_temporal(v)))
        })
}

/// One entity's `add_records` row: its properties under their column names (key values
/// canonical), where it comes from, its lineage note, its valid times and its status.
fn entity_row(ent: &Entity, keys: Option<&Vec<String>>) -> Map<String, Value> {
    let mut row = Map::new();
    for (k, v) in &ent.properties {
        let col = column_name(k);
        let v = if keys.is_some_and(|ks| ks.contains(&col)) {
            canonical_key_value(v)
        } else {
            v.clone()
        };
        row.insert(col, v);
    }
    if let Some(first_prov) = ent.provenance.first() {
        row.insert(
            "_locator".to_string(),
            Value::String(first_prov.to_locator()),
        );
        if let Some(ev) = verified_evidence(first_prov) {
            row.insert("_evidence".to_string(), Value::String(ev.to_string()));
        }
    }
    if let Some(l) = &ent.lineage {
        row.insert("_note".to_string(), Value::String(lineage_note(l)));
    }
    for key in ["recorded_at", "superseded_at"] {
        if let Some(value) = ent.properties.get(key) {
            row.insert(format!("_{key}"), value.clone());
        }
    }
    for (prop, _, norm) in temporal_props(&ent.properties) {
        if let Some(norm) = norm {
            row.insert(format!("_{prop}"), Value::String(norm));
        }
    }
    if let Some(st) = ent.status {
        row.insert("_status".to_string(), json!(st.as_str()));
        if st == FactStatus::Retracted {
            if let Some(r) = ent
                .retracted_reason
                .as_deref()
                .filter(|r| !r.trim().is_empty())
            {
                row.insert("_retracted_reason".to_string(), json!(r));
            }
        }
    }
    row
}

/// The name an entity is written under: its display name, else its id.
fn entity_display(ent: &Entity) -> String {
    ent.display_name()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| ent.id.clone())
}

/// A relation's `save_concept` verb and the target name it is written with (as found and
/// trimmed), or `None` when the relation is not written.
fn relation_ends<'a>(
    rel: &'a Relation,
    names: &'a HashMap<&str, String>,
) -> Option<(String, &'a str)> {
    if rel.relation_type.trim().is_empty() {
        return None;
    }
    let verb = relation_verb(&rel.relation_type);
    let target = names
        .get(rel.target_id.as_str())
        .map(String::as_str)
        .unwrap_or(rel.target_id.as_str());
    (!verb.trim().is_empty() && !target.trim().is_empty()).then_some((verb, target))
}

/// One relation of a concept as `save_concept` takes it.
fn relation_item(
    rel: &Relation,
    verb: &str,
    target_trimmed: &str,
    status_by_id: &HashMap<&str, Option<FactStatus>>,
) -> Value {
    let evidence = rel
        .provenance
        .first()
        .and_then(verified_evidence)
        .map(str::to_string)
        .unwrap_or_default();
    let description = match &rel.lineage {
        Some(l) => format!("{} -> {} ({})", verb, target_trimmed, lineage_note(l)),
        None => format!("{} -> {}", verb, target_trimmed),
    };
    let mut r = json!({
        "relation": verb,
        "target": target_trimmed,
        "description": description,
        "evidence": evidence
    });
    for (prop, _, norm) in temporal_props(&rel.properties) {
        if let Some(norm) = norm {
            r[prop] = Value::String(norm);
        }
    }
    if !rel.properties.is_empty() {
        r["properties"] = json!(rel.properties);
    }
    // A relation of a superseded or retracted entity version is no current fact either.
    let status = rel
        .status
        .or_else(|| status_by_id.get(rel.source_id.as_str()).copied().flatten());
    if let Some(st) = status {
        r["status"] = json!(st.as_str());
        if st == FactStatus::Retracted {
            if let Some(reason) = rel
                .retracted_reason
                .as_deref()
                .filter(|x| !x.trim().is_empty())
            {
                r["retracted_reason"] = json!(reason);
            }
        }
    }
    r
}

pub fn serialize(ir: &OntologyIR) -> Value {
    serialize_with_options(ir, AomSerializeOptions::default())
}

pub fn serialize_with_options(ir: &OntologyIR, opts: AomSerializeOptions) -> Value {
    let mut bytes = Vec::new();
    // Writing into a `Vec` cannot fail.
    let _ = write(ir.clone(), opts, &mut bytes);
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// Writes the tool arguments into `out` while consuming `ir`: each concept and record is
/// built as a small `Value`, written and dropped before the next. Keys come in the order
/// a `Value` tree writes them (sorted): `concepts`, `entities`, `glossary`, `held`, `meta`,
/// `passages`, `records`, `source`. `meta` names invalid valid times of records written
/// after it, so those are found first.
pub(crate) fn write(
    mut ir: OntologyIR,
    opts: AomSerializeOptions,
    out: &mut dyn std::io::Write,
) -> std::io::Result<()> {
    // Names that share a file stem are qualified here, including a ZIP or a `--merge`
    // whose notes were read as a property graph (that format keeps the file stem).
    #[cfg(feature = "documents")]
    crate::preprocess::obsidian::disambiguate_aom_note_names(&mut ir);
    // Every type that has records needs a `define_entity`, and every record key a
    // column (see [`store_names`]).
    let mut seen_props: BTreeMap<&str, BTreeMap<&str, Vec<&Value>>> = BTreeMap::new();
    for ent in &ir.entities {
        let slot = seen_props.entry(ent.entity_type.as_str()).or_default();
        for (k, v) in &ent.properties {
            slot.entry(k.as_str()).or_default().push(v);
        }
    }
    let names = store_names(&ir);

    // 1. Entity schema definitions -> `define_entity` arguments
    let mut keys_by_type: HashMap<&str, Vec<String>> = HashMap::new();
    let mut entity_defs: Vec<Value> = Vec::with_capacity(names.len());
    for sn in &names {
        let type_name = sn.entity_type.as_str();
        if type_name.trim().is_empty() {
            continue;
        }
        let et = ir.schema.entity_types.iter().find(|t| t.name == type_name);
        let mut columns: Vec<Value> = Vec::new();
        let mut col_names: BTreeSet<String> = BTreeSet::new();
        // Precompute declared keys (as column names) so columns can mark `key: true`.
        let mut all_col_names: BTreeSet<String> = sn.columns.values().cloned().collect();
        if all_col_names.is_empty() {
            all_col_names.insert("name".to_string());
        }
        let keys: Vec<String> = match et.filter(|et| !et.keys.is_empty()) {
            Some(et) => et.keys.iter().map(|k| column_name(k)).collect(),
            None => ["name", "title"]
                .into_iter()
                .find(|k| all_col_names.contains(*k))
                .map(str::to_string)
                .or_else(|| all_col_names.iter().next().cloned())
                .into_iter()
                .collect(),
        };
        let keys: Vec<String> = keys
            .into_iter()
            .filter(|k| all_col_names.contains(k))
            .collect();

        let is_col_constraint_kind = |k: &str| {
            matches!(
                k.to_ascii_lowercase().as_str(),
                "unique" | "pattern" | "range"
            )
        };
        let constraint_json = |c: &crate::schema::SchemaConstraint, include_target: bool| {
            let mut obj = Map::new();
            obj.insert("kind".into(), json!(c.kind));
            if include_target {
                obj.insert("target".into(), json!(c.target));
            }
            if c.kind.eq_ignore_ascii_case("pattern") {
                if let Some(pat) = c.params.get("pattern").and_then(Value::as_str) {
                    obj.insert("pattern".into(), json!(pat));
                }
            }
            if !c.params.is_null() {
                obj.insert("params".into(), c.params.clone());
            }
            Value::Object(obj)
        };

        for prop in &sn.order {
            let name = sn.columns[prop].clone();
            if !col_names.insert(name.clone()) {
                continue;
            }
            let display_name = to_display_name(&to_snake_case(prop));
            let col_constraints: Vec<Value> = ir
                .schema
                .constraints
                .iter()
                .filter(|c| {
                    let (ty, target_prop) = c.split_target();
                    let p = target_prop.or_else(|| c.property());
                    ty == type_name
                        && p.is_some_and(|tp| tp == prop || column_name(tp) == name)
                        && is_col_constraint_kind(&c.kind)
                })
                .map(|c| constraint_json(c, false))
                .collect();
            let is_key = keys.contains(&name);
            match et.and_then(|et| et.properties.get(prop)) {
                Some(col_def) => {
                    let mut col = json!({
                        "name": name,
                        "type": map_column_type(&col_def.prop_type),
                        "display_name": display_name,
                        "required": col_def.required
                    });
                    if let Some(ref vals) = col_def.enum_values {
                        col["enum_values"] = json!(vals);
                    }
                    if let Some(ref u) = col_def.unit {
                        col["unit"] = json!(u);
                    }
                    if let Some(ref d) = col_def.description {
                        col["description"] = json!(d);
                    }
                    if is_key {
                        col["key"] = json!(true);
                    }
                    if !col_constraints.is_empty() {
                        col["constraints"] = json!(col_constraints);
                    }
                    columns.push(col);
                }
                None => {
                    let values = seen_props
                        .get(type_name)
                        .and_then(|p| p.get(prop.as_str()))
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let mut col = json!({
                        "name": name,
                        "type": observed_type(values),
                        "display_name": display_name,
                        "required": false
                    });
                    if is_key {
                        col["key"] = json!(true);
                    }
                    if !col_constraints.is_empty() {
                        col["constraints"] = json!(col_constraints);
                    }
                    columns.push(col);
                }
            }
        }
        if columns.is_empty() {
            col_names.insert("name".to_string());
            let mut col =
                json!({"name": "name", "type": "text", "display_name": "Name", "required": false});
            if keys.contains(&"name".to_string()) {
                col["key"] = json!(true);
            }
            columns.push(col);
        }

        keys_by_type.insert(type_name, keys.clone());

        // Type-level ontology block (AOM-187): emitted only when at least one rule is present.
        let mut ontology = Map::new();
        if let Some(et) = et {
            if let Some(ref parent) = et.subclass_of {
                ontology.insert("subclass_of".into(), json!(parent));
            }
            if !et.disjoint_with.is_empty() {
                ontology.insert("disjoint_with".into(), json!(et.disjoint_with));
            }
            if !et.keys.is_empty() && !keys.is_empty() {
                ontology.insert("key".into(), json!(keys));
            }
            if let Some(iri) = et
                .iri
                .as_ref()
                .filter(|_| et.iri_source != Some(crate::schema::IriSource::Builtin))
            {
                ontology.insert("iri".into(), json!(iri));
            }
            if !et.same_as.is_empty() {
                ontology.insert("same_as".into(), json!(et.same_as));
            }
        }
        let entity_constraints: Vec<Value> = ir
            .schema
            .constraints
            .iter()
            .filter(|c| {
                let (ty, target_prop) = c.split_target();
                if ty != type_name {
                    return false;
                }
                let p = target_prop.or_else(|| c.property());
                let emitted_on_col = p.is_some_and(|tp| col_names.contains(&column_name(tp)))
                    && is_col_constraint_kind(&c.kind);
                !emitted_on_col
            })
            .map(|c| constraint_json(c, true))
            .collect();
        // A multi-column foreign key: the store keeps the Term's `ontology.constraints` as
        // given, so the key's pairs and auto-ontology-mcp's name for it travel there.
        let mut entity_constraints = entity_constraints;
        // So do the rules (symmetric, transitive, inverse_of, reflexive, irreflexive,
        // asymmetric, property_chain) and the declared iri, same_as, subclass_of and
        // disjoint_with of relations from this type.
        let mut relation_rules: Vec<Value> = ir
            .schema
            .constraints
            .iter()
            .filter(|c| relation_rule_owner(&ir.schema, c) == Some(type_name))
            .map(|c| constraint_json(c, true))
            .collect();
        relation_rules.extend(
            ir.schema
                .relation_types
                .iter()
                .filter(|r| relation_source_owner(&ir.schema, r) == Some(type_name))
                .filter_map(relation_type_entry),
        );
        if !relation_rules.is_empty() {
            debug!(
                entity_type = type_name,
                rules = relation_rules.len(),
                "relation rules and metadata kept in define_entity.ontology.constraints"
            );
        }
        entity_constraints.extend(relation_rules);
        for rt in ir
            .schema
            .relation_types
            .iter()
            .filter(|r| r.source == type_name)
        {
            let Some(key) = relation_key_name(rt, &names) else {
                continue;
            };
            entity_constraints.push(json!({
                "kind": "foreign_key",
                "target": type_name,
                "params": {
                    "relation": rt.name,
                    "references": rt.target,
                    "constraints": [key],
                    "key_columns": rt.key_columns,
                }
            }));
        }
        // A storage hint, not a rule on the facts (auto-ontology-mcp AOM-243 keeps it as
        // `catalog_table.partition_key`); the store keeps ontology constraints as given.
        if let Some(et) = et.filter(|et| !et.partition_key.is_empty()) {
            entity_constraints.push(json!({
                "kind": "partition_key",
                "target": type_name,
                "params": {"properties": et.partition_key},
            }));
        }
        if !entity_constraints.is_empty() {
            ontology.insert("constraints".into(), json!(entity_constraints));
        }

        let mut def = json!({
            "name": type_name,
            "table": sn.table,
            "description": et
                .and_then(|et| et.description.clone())
                .unwrap_or_else(|| format!("{type_name} entity")),
            "keys": keys,
            "synonyms": et.map(|et| et.synonyms.clone()).unwrap_or_default(),
            "columns": columns
        });
        if !ontology.is_empty() {
            def["ontology"] = Value::Object(ontology);
        }
        entity_defs.push(def);
    }

    drop(seen_props);

    // Names and statuses of the entities, and every valid time a record or relation
    // cannot state, in the order the rows and relations come in the source.
    let mut entity_name_by_id: HashMap<&str, String> = HashMap::new();
    let mut omitted_temporal: Vec<String> = Vec::new();
    for ent in &ir.entities {
        let display = entity_display(ent);
        if !ent.entity_type.trim().is_empty() {
            for (prop, v, norm) in temporal_props(&ent.properties) {
                if norm.is_none() {
                    omitted_temporal.push(format!("{} {:?} _{prop}={v}", ent.entity_type, display));
                }
            }
        }
        entity_name_by_id.insert(ent.id.as_str(), display);
    }
    let status_by_id: HashMap<&str, Option<FactStatus>> = ir
        .entities
        .iter()
        .map(|e| (e.id.as_str(), e.status))
        .collect();
    // source id -> the relations written on its concept, as indices.
    let mut rels_by_source: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, rel) in ir.relations.iter().enumerate() {
        let Some((verb, target_name)) = relation_ends(rel, &entity_name_by_id) else {
            continue;
        };
        for (prop, v, norm) in temporal_props(&rel.properties) {
            if norm.is_none() {
                let source_name = entity_name_by_id
                    .get(rel.source_id.as_str())
                    .map(String::as_str)
                    .unwrap_or(rel.source_id.as_str());
                omitted_temporal.push(format!(
                    "relation {source_name} {verb} -> {target_name} {prop}={v}"
                ));
            }
        }
        rels_by_source
            .entry(rel.source_id.as_str())
            .or_default()
            .push(i);
    }

    // 3. Concepts with snake_case relation verbs -> `save_concept` arguments
    out.write_all(b"{\"concepts\":[")?;
    let mut items = Items::new();
    let mut concepts = 0usize;
    for c in type_concepts(&ir) {
        items.value(out, &c)?;
        concepts += 1;
    }
    // Versions of one name share a Term: older versions first, so the current one's
    // description, body and relations are written last.
    let mut by_version: Vec<usize> = (0..ir.entities.len()).collect();
    by_version.sort_by_key(|&i| ir.entities[i].status.is_none());
    // A relation the store already holds as superseded or retracted (from an older
    // version of the same Term) is current again only when said so.
    let mut retired_triples: BTreeSet<(String, String, String)> = BTreeSet::new();
    for i in by_version {
        let ent = &ir.entities[i];
        let name = entity_display(ent);
        if name.trim().is_empty() {
            continue;
        }
        let locator = ent
            .provenance
            .first()
            .map(|p| p.to_locator())
            .unwrap_or_else(|| ir.meta.input_modality.as_str().to_string());
        let evidence = ent
            .provenance
            .first()
            .and_then(verified_evidence)
            .map(str::to_string)
            .unwrap_or_default();
        let description = format!("{} ({})", name, ent.entity_type);
        let mut body = format!(
            "## Overview\nType: {}\nProperties: {}",
            ent.entity_type,
            serde_json::to_string(&ent.properties).unwrap_or_default()
        );
        if let Some(l) = &ent.lineage {
            body.push_str(&format!(
                "\n\n## Lineage\n- Accepted by: {}\n- Strategy: {}\n- Models: {}\n- Source BLAKE3: {}",
                l.accepted_by,
                l.strategy,
                l.models.join(", "),
                l.source_blake3
            ));
        }
        let mut relations: Vec<Value> = Vec::new();
        for j in rels_by_source.remove(ent.id.as_str()).unwrap_or_default() {
            let rel = &ir.relations[j];
            let Some((verb, target_name)) = relation_ends(rel, &entity_name_by_id) else {
                continue;
            };
            let target = target_name.trim();
            let mut r = relation_item(rel, &verb, target, &status_by_id);
            let triple = (name.clone(), verb, target.to_string());
            if r.get("status").is_some() {
                retired_triples.insert(triple);
            } else if retired_triples.contains(&triple) {
                r["status"] = json!("unverified");
            }
            relations.push(r);
        }
        let c = json!({
            "name": name,
            "description": description,
            "body": body,
            "synonyms": ent.aliases,
            "locator": locator,
            "evidence": evidence,
            "relations": relations
        });
        items.value(out, &c)?;
        concepts += 1;
    }
    drop((rels_by_source, retired_triples));
    // Every relation is written; the records below need only the entities.
    ir.relations = Vec::new();
    out.write_all(b"]")?;

    // 1. Entity definitions, built above.
    out.write_all(b",\"entities\":")?;
    serde_json::to_writer(&mut *out, &entity_defs)?;

    // 5. Glossary entries -> `save_glossary` items (require non-empty name and definition)
    let mut omitted_glossary = 0usize;
    out.write_all(b",\"glossary\":[")?;
    let mut items = Items::new();
    for g in &ir.glossary {
        let name = g.name.trim();
        let def = g.definition.trim();
        if name.is_empty() || def.is_empty() {
            omitted_glossary += 1;
            continue;
        }
        items.value(out, &json!({ "name": name, "definition": def }))?;
    }
    out.write_all(b"]")?;

    // 6. Held facts (conflicts, schema violations, unverified candidates)
    out.write_all(b",\"held\":[")?;
    let mut items = Items::new();
    for h in &ir.held {
        items.value(out, &held_item(h))?;
    }
    out.write_all(b"]")?;

    let mut meta = serde_json::to_value(&ir.meta).unwrap_or_else(|_| json!({}));
    if let Some(m) = meta.as_object_mut() {
        m.insert("contract".into(), json!(CONTRACT));
        m.insert("contract_version".into(), json!(CONTRACT_VERSION));
        let mut extra_warnings = store_loss_warnings(&ir);
        if !omitted_temporal.is_empty() {
            extra_warnings.push(format!(
                "auto_ontology_mcp: omitted invalid temporal metadata ({}): {}",
                omitted_temporal.len(),
                omitted_temporal.join("; ")
            ));
        }
        if omitted_glossary > 0 {
            extra_warnings.push(format!(
                "auto_ontology_mcp: omitted {omitted_glossary} blank glossary entry(ies)"
            ));
        }
        let extra_warnings = fold_store_loss_lines(extra_warnings);
        if !extra_warnings.is_empty() {
            let w = m.entry("warnings").or_insert_with(|| json!([]));
            if let Some(a) = w.as_array_mut() {
                a.extend(extra_warnings.into_iter().map(Value::String));
            }
        }
    }
    out.write_all(b",\"meta\":")?;
    serde_json::to_writer(&mut *out, &meta)?;
    drop(meta);

    // 4. Passages -> `save_passages` items (kind is quote, summary or note)
    out.write_all(b",\"passages\":[")?;
    let mut items = Items::new();
    let mut passages = 0usize;
    for p in ir.passages.iter().filter(|p| !p.text.trim().is_empty()) {
        let mut v = json!({
            "text": p.text,
            "kind": passage_kind(&p.kind),
            "locator": p.locator,
            "terms": p.terms
        });
        if let Some(h) = &p.heading {
            v["heading"] = json!(h);
        }
        items.value(out, &v)?;
        passages += 1;
    }
    out.write_all(b"]")?;

    // 2. Records grouped by entity type -> `add_records` arguments, each entity dropped
    // once its row is written.
    drop((entity_name_by_id, status_by_id));
    let records = ir.entities.len();
    let mut of_type: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, ent) in ir.entities.iter().enumerate() {
        if !ent.entity_type.trim().is_empty() {
            of_type.entry(ent.entity_type.clone()).or_default().push(i);
        }
    }
    let mut slots: Vec<Option<Entity>> = std::mem::take(&mut ir.entities)
        .into_iter()
        .map(Some)
        .collect();
    let (mut retired_rows, mut linked_rows) = (0usize, 0usize);
    out.write_all(b",\"records\":[")?;
    let mut batches = Items::new();
    for (entity_name, idx) in of_type {
        let keys = keys_by_type.get(entity_name.as_str());
        let key_cols = keys.map(Vec::as_slice).unwrap_or(&[]);
        batches.next(out)?;
        out.write_all(b"{\"create_missing_refs\":")?;
        serde_json::to_writer(&mut *out, &opts.create_missing_refs)?;
        out.write_all(b",\"entity\":")?;
        serde_json::to_writer(&mut *out, &entity_name)?;
        out.write_all(b",\"on_conflict\":")?;
        serde_json::to_writer(&mut *out, opts.on_conflict.as_str())?;
        out.write_all(b",\"records\":[")?;
        let statuses: Vec<Option<FactStatus>> = idx
            .iter()
            .map(|&i| slots[i].as_ref().and_then(|e| e.status))
            .collect();
        retired_rows += statuses.iter().filter(|st| st.is_some()).count();
        let mut successors = Successors::default();
        let mut rows = Items::new();
        for k in version_order(&statuses) {
            let Some(ent) = slots[idx[k]].take() else {
                continue;
            };
            let mut row = entity_row(&ent, keys);
            drop(ent);
            if successors.link(&mut row, statuses[k], key_cols) {
                linked_rows += 1;
            }
            rows.value(out, &Value::Object(row))?;
        }
        out.write_all(b"]}")?;
    }
    drop(slots);
    out.write_all(b"]")?;

    out.write_all(b",\"source\":")?;
    serde_json::to_writer(&mut *out, &source_value(&ir))?;
    out.write_all(b"}")?;
    debug!(
        entities = entity_defs.len(),
        records,
        concepts,
        passages,
        held = ir.held.len(),
        retired_rows,
        linked_rows,
        contract_version = CONTRACT_VERSION,
        "auto_ontology_mcp serialized"
    );
    Ok(())
}

/// A held fact (conflict, schema violation, unverified candidate) as the store keeps it.
fn held_item(h: &crate::ir::HeldFact) -> Value {
    let quote = h
        .provenance
        .as_ref()
        .and_then(|p| p.evidence.as_deref())
        .filter(|q| !q.is_empty())
        .or_else(|| {
            h.detail
                .as_ref()
                .and_then(|d| {
                    d.get("dropped_evidence")
                        .or_else(|| d.get("quote"))
                        .and_then(Value::as_str)
                })
                .filter(|q| !q.is_empty())
        });
    let split_ends = (h.kind == "relation")
        .then(|| h.name.split_once(" -> "))
        .flatten();
    let source_name = h
        .ends
        .source_name
        .as_deref()
        .or_else(|| split_ends.map(|(s, _)| s.trim()));
    let target_name = h
        .ends
        .target_name
        .as_deref()
        .or_else(|| split_ends.map(|(_, t)| t.trim()));

    let mut item = json!({
        "kind": h.kind,
        "type": h.fact_type,
        "name": h.name,
        "reason": h.reason.as_str(),
    });
    let obj = item.as_object_mut().unwrap();
    if let Some(q) = quote {
        obj.insert("quote".into(), json!(q));
    }
    if let Some(sn) = source_name {
        obj.insert("source_name".into(), json!(sn));
    }
    if let Some(tn) = target_name {
        obj.insert("target_name".into(), json!(tn));
    }
    if let Some(ref st) = h.ends.source_type {
        obj.insert("source_type".into(), json!(st));
    }
    if let Some(ref tt) = h.ends.target_type {
        obj.insert("target_type".into(), json!(tt));
    }
    if let Some(ref d) = h.detail {
        obj.insert("detail".into(), d.clone());
    }
    item
}

/// `source` with the authority and URI the tags give, and a title when it has neither.
fn source_value(ir: &OntologyIR) -> Value {
    let mut source = serde_json::to_value(&ir.source).unwrap_or_else(|_| json!({}));
    if let Some(obj) = source.as_object_mut() {
        if let Some(auth) = ir
            .source
            .tags
            .get("authority")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            obj.insert("authority".into(), Value::String(auth.to_string()));
        }
        let resolved_uri = ir
            .source
            .uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                ir.source
                    .tags
                    .get("uri")
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        match resolved_uri {
            Some(uri) => {
                obj.insert("uri".into(), Value::String(uri.to_string()));
            }
            None => {
                obj.remove("uri");
            }
        }
        if !obj.is_empty() {
            let has_title = obj
                .get("title")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let has_uri = obj
                .get("uri")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_title && !has_uri {
                obj.insert(
                    "title".into(),
                    Value::String(ir.meta.input_modality.as_str().to_string()),
                );
            }
        }
    }

    source
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    type VersionedRow = (Map<String, Value>, Option<FactStatus>);

    /// One type's rows in the order the writer sends them, linked as it links them.
    fn version_rows(rows: Vec<VersionedRow>, keys: &[String]) -> (Vec<Value>, usize) {
        let statuses: Vec<Option<FactStatus>> = rows.iter().map(|(_, st)| *st).collect();
        let mut rows: Vec<Option<Map<String, Value>>> =
            rows.into_iter().map(|(r, _)| Some(r)).collect();
        let mut successors = Successors::default();
        let mut linked = 0;
        let mut out = Vec::new();
        for i in version_order(&statuses) {
            let mut row = rows[i].take().unwrap();
            if successors.link(&mut row, statuses[i], keys) {
                linked += 1;
            }
            out.push(Value::Object(row));
        }
        (out, linked)
    }

    fn versions() -> Vec<VersionedRow> {
        vec![
            (
                row(
                    json!({"name": "rent ", "amount": 1000, "_status": "superseded",
                    "_valid_from": "2026-11-01", "_valid_until": "2026-11-15"}),
                ),
                Some(FactStatus::Superseded),
            ),
            (row(json!({"name": "Rent", "amount": 1200})), None),
            (
                row(json!({"name": "Taxi", "amount": 50, "_status": "retracted"})),
                Some(FactStatus::Retracted),
            ),
        ]
    }

    #[test]
    fn current_records_go_first_and_old_versions_name_their_successor() {
        let keys = vec!["name".to_string()];
        let (out, linked) = version_rows(versions(), &keys);
        let names: Vec<&str> = out.iter().map(|r| r["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Rent", "rent ", "Taxi"]);
        assert_eq!(linked, 1);
        let current = &out[0];
        assert!(current.get("_status").is_none() && current.get("_note").is_none());
        let old = &out[1];
        assert_eq!(old["_superseded_by"], json!({"keys": {"name": "Rent"}}));
        assert_eq!(old["amount"], 1000);
        assert_eq!(
            (old["_valid_from"].as_str(), old["_valid_until"].as_str()),
            (Some("2026-11-01"), Some("2026-11-15")),
            "a version keeps its own validity"
        );
        // A withdrawn fact without a current version names no successor.
        assert_eq!(out[2]["_status"], "retracted");
        assert!(out[2].get("_superseded_by").is_none());
    }

    #[test]
    fn without_keys_no_successor_is_named() {
        let (out, linked) = version_rows(versions(), &[]);
        assert_eq!(linked, 0);
        assert!(out.iter().all(|r| r.get("_superseded_by").is_none()));
    }

    #[test]
    fn pluralize_table_matches_auto_ontology_mcp_pitfalls_forms() {
        for (entity, want) in [
            ("Branch", "branches"),
            ("Box", "boxes"),
            ("Dish", "dishes"),
            ("Address", "addresses"),
            ("Class", "classes"),
            ("Repairs", "repairs"),
            ("Orders", "orders"),
            ("Company", "companies"),
            ("Copy", "copies"),
            ("Category", "categories"),
            ("Day", "days"),
            ("Survey", "surveys"),
            ("Biy", "biys"),
            ("Deploy", "deploys"),
            ("Guy", "guys"),
            ("Y", "ys"),
            ("Member", "members"),
            ("Hold", "holds"),
            ("Loan", "loans"),
            ("Person", "persons"),
            ("RegionalContract", "regional_contracts"),
            ("직원", "entity_9fb47775s"),
        ] {
            assert_eq!(pluralize_table(entity), want, "{entity}");
        }
    }

    #[test]
    fn observed_type_infers_iso_dates_and_timestamps_only() {
        let check = |vals: Vec<Value>| -> &'static str {
            let refs: Vec<&Value> = vals.iter().collect();
            observed_type(&refs)
        };

        assert_eq!(check(vec![]), "text");
        assert_eq!(check(vec![Value::Null, Value::Null]), "text");

        // Exact 10-char ISO calendar dates -> "date"
        assert_eq!(
            check(vec![
                Value::Null,
                json!("2026-03-15"),
                json!("2024-02-29"),
                Value::Null,
            ]),
            "date"
        );

        // ISO timestamps (`YYYY-MM-DD` + `T` or space + valid time) -> "datetime"
        assert_eq!(
            check(vec![
                Value::Null,
                json!("2026-03-15T09:30:00Z"),
                json!("2026-03-16 14:05"),
                json!("2026-03-17T08:00:00.250+09:00"),
            ]),
            "datetime"
        );

        // Mixed "date" and "datetime" -> "datetime"
        assert_eq!(
            check(vec![json!("2026-03-15"), json!("2026-03-16T09:30:00Z")]),
            "datetime"
        );
        assert_eq!(
            check(vec![
                json!("2026-03-16 09:30:00"),
                Value::Null,
                json!("2026-03-15"),
            ]),
            "datetime"
        );

        // Partial dates, non-ISO spellings, invalid calendar dates/times, and mixed types -> "text"
        for bad in [
            vec![json!("2026")],
            vec![json!("2026-03")],
            vec![json!("2026-3-5")],
            vec![json!("2026/03/15")],
            vec![json!("2026.03.15")],
            vec![json!("March 15, 2026")],
            vec![json!("2026-02-29")],
            vec![json!("2026-02-30")],
            vec![json!("2026-13-01")],
            vec![json!(" 2026-03-15")],
            vec![json!("2026-03-15 ")],
            vec![json!("2026-03-15T24:00:00Z")],
            vec![json!("2026-02-29T10:00:00Z")],
            vec![json!("2026-03-15"), json!("2026")],
            vec![json!("2026-03-15"), json!("2026-03")],
            vec![json!("2026-03-15"), json!("pending")],
            vec![json!("2026-03-15"), json!(2026)],
            vec![json!("2026-03-15T09:30:00Z"), json!("pending")],
            vec![json!("Naru Sol")],
        ] {
            assert_eq!(check(bad.clone()), "text", "{bad:?}");
        }

        // Scalar numeric and boolean inference stays intact.
        assert_eq!(check(vec![json!(1), json!(42)]), "integer");
        assert_eq!(check(vec![json!(1), json!(2.5)]), "number");
        assert_eq!(
            check(vec![json!(true), Value::Null, json!(false)]),
            "boolean"
        );
    }
}
