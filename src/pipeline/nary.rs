//! N-ary relations read from table rows (`property_graph` 1.4, Meta Ontology Lean MOL-120).
//!
//! A relation type with `roles` (a LinkML `represents_relationship` class, or `roles` in
//! this engine's schema) is one fact per table row: each role column names the entity
//! that plays that role, and the relation's property columns are the fact's properties.
//! `Prescription(prescriber: Doctor, patient: Patient, drug: Drug, dose, date)` over
//! `prescriber,patient,drug,dose,date` gives one `Prescription` fact per row with
//! `roles: {prescriber, patient, drug}` and `properties: {dose, date}`, read without a
//! model.
//!
//! A column belongs to a role when its header is the role's name (case, spaces, `_` and
//! `-` do not count), or the role's entity type when no other role has that type. A role
//! value names an entity of the role's type (by `name`, a key or an alias); when the
//! output has none, the cell makes one, as a table column of that type would. Nothing is
//! dropped silently: a row whose required role or property is empty, whose role counts
//! break `min` / `max`, or whose role names an entity the row cannot make is held as
//! `schema_violation` with what was missing.
//!
//! Runs after the strategy, before lineage is stamped, so every strategy and every
//! output gets the same facts. A table that lacks a column for some required role is not
//! about that relation and is left alone. Binary facts of the same relation type that a
//! row's two first roles gave (a pair of columns read as `source -> target`) are
//! replaced by the n-ary fact that holds them.

use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use tracing::{debug, info};

use crate::ir::{
    conflict_hold, same_value, Entity, HeldEnds, HeldFact, HeldReason, Modality, OntologyIR,
    Provenance, Relation,
};
use crate::pipeline::grounded_v2::structured::{Cell, Table};
use crate::pipeline::grounded_v3::structured_ext::detect_and_parse_extended;
use crate::pipeline::grounded_v5::borrow_full_text;
use crate::pipeline::schema_driven::record_table::{text_base, RelationColumns};
use crate::pipeline::schema_driven::{held_relation_value, SchemaIndex};
use crate::preprocess::PreprocessedInput;
use crate::schema::{OntologySchema, PropertyDef, RelationTypeDef};

/// What one call added, for logs and tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NaryCounts {
    /// N-ary relation facts written.
    pub facts: usize,
    /// Rows held instead.
    pub held: usize,
    /// Entities made from role cells the output had no entity for.
    pub entities: usize,
    /// Binary facts replaced by the n-ary fact that holds them.
    pub replaced: usize,
    /// Property values of binary facts read from their row (`EMPLOYS.since`).
    pub filled: usize,
}

/// Header text as a match key: lowercase letters and digits only.
fn key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Binary relation types with properties that some fact of theirs has none of: a table
/// row may hold them.
fn binary_without_properties(ir: &OntologyIR) -> Vec<RelationTypeDef> {
    ir.schema
        .relation_types
        .iter()
        .filter(|rt| !rt.is_nary() && !rt.properties.is_empty())
        .filter(|rt| {
            ir.relations.iter().any(|r| {
                r.relation_type == rt.name
                    && r.roles.is_empty()
                    && !rt.properties.keys().any(|p| r.properties.contains_key(p))
            })
        })
        .cloned()
        .collect()
}

/// Reads the n-ary relations of `ir.schema` from the tables in `input`'s text into `ir`,
/// and the properties of binary facts from the rows they were read from. Does nothing
/// (and parses nothing) when the schema has no relation with `roles` and no binary fact
/// lacks its relation's properties.
///
/// With `user_schema` (the caller sent the schema) the values of binary facts are read as
/// entity properties are: typed, and held when the schema does not let them in.
pub fn apply(input: &PreprocessedInput, ir: &mut OntologyIR, user_schema: bool) -> NaryCounts {
    let mut counts = NaryCounts::default();
    let binary = binary_without_properties(ir);
    if binary.is_empty()
        && !ir
            .schema
            .relation_types
            .iter()
            .any(RelationTypeDef::is_nary)
    {
        return counts;
    }
    // Under the caller's schema a table cut into chunks is read whole: only its first chunk
    // has the headers.
    let all_text = input.chunks.iter().all(|c| c.modality == Modality::Text);
    let texts: Vec<(Cow<'_, str>, usize)> = if user_schema && all_text {
        vec![(borrow_full_text(input), text_base(input))]
    } else {
        input
            .chunks
            .iter()
            .filter(|c| c.modality == Modality::Text)
            .filter_map(|c| {
                let base = c.provenance.char_start.unwrap_or(0);
                Some((Cow::Borrowed(c.text.as_deref()?), base))
            })
            .collect()
    };
    for (text, base) in texts {
        let Some(parsed) = detect_and_parse_extended(&text, &input.detected_mime) else {
            continue;
        };
        for table in &parsed.tables {
            let rels: Vec<RelationTypeDef> = ir
                .schema
                .relation_types
                .iter()
                .filter(|r| r.is_nary())
                .cloned()
                .collect();
            for rt in &rels {
                read_table(table, rt, base, ir, &mut counts);
            }
            for rt in &binary {
                if user_schema {
                    fill_binary_checked(table, rt, base, ir, &mut counts);
                } else {
                    fill_binary(table, rt, base, ir, &mut counts);
                }
            }
        }
    }
    if counts != NaryCounts::default() {
        info!(
            facts = counts.facts,
            held = counts.held,
            entities_made = counts.entities,
            binary_replaced = counts.replaced,
            binary_properties = counts.filled,
            "n-ary relations and relation properties read from table rows"
        );
    }
    counts
}

/// Removes the table pass's `column "h" matches nothing` warnings of columns read now.
fn forget_unmatched(ir: &mut OntologyIR, table: &Table, cols: impl Iterator<Item = usize>) {
    let headers: Vec<&str> = cols
        .filter_map(|c| table.headers.get(c).map(String::as_str))
        .collect();
    ir.meta.warnings.retain(|w| {
        !headers
            .iter()
            .any(|h| *w == format!("column \"{h}\" matches nothing in the schema"))
    });
}

/// Columns of `table` holding the properties of `rt`, by name or alias.
fn property_columns(
    table: &Table,
    rt: &RelationTypeDef,
    taken: &HashSet<usize>,
) -> Vec<(String, usize)> {
    let headers: Vec<String> = table.headers.iter().map(|h| key(h)).collect();
    let mut out = Vec::new();
    for (pname, pdef) in &rt.properties {
        let wanted: Vec<String> = std::iter::once(pname)
            .chain(&pdef.aliases)
            .map(|n| key(n))
            .collect();
        if let Some(c) = headers
            .iter()
            .position(|h| wanted.contains(h))
            .filter(|c| !taken.contains(c))
        {
            out.push((pname.clone(), c));
        }
    }
    out
}

/// The char range of each row, its cells' first start to their last end.
fn row_spans(table: &Table, base: usize) -> Vec<(usize, usize)> {
    table
        .rows
        .iter()
        .map(|row| {
            let cells = row.iter().flatten();
            let lo = cells
                .clone()
                .map(|c| c.char_start)
                .min()
                .unwrap_or(usize::MAX);
            let hi = cells.map(|c| c.char_end).max().unwrap_or(0);
            (lo.saturating_add(base), hi.saturating_add(base))
        })
        .collect()
}

/// The row of `spans` that holds chars `s..e`.
fn row_at(spans: &[(usize, usize)], s: usize, e: usize) -> Option<usize> {
    let at = spans.partition_point(|(lo, _)| *lo <= s);
    at.checked_sub(1).filter(|&i| spans[i].1 >= e)
}

/// Where a fact was first stated, in chars.
fn first_span(r: &Relation) -> Option<(usize, usize)> {
    r.provenance
        .iter()
        .find_map(|p| Some((p.char_start?, p.char_end?)))
}

/// [`fill_binary`] under the caller's schema. Values go through the conversion entity
/// properties take, and one the schema does not let in is held instead of written as text.
/// Other rows that name the same two ends (a course taken twice) state the same fact: a
/// value that differs from the first row's is held as a conflict.
fn fill_binary_checked(
    table: &Table,
    rt: &RelationTypeDef,
    base: usize,
    ir: &mut OntologyIR,
    counts: &mut NaryCounts,
) {
    let schema = ir.schema.clone();
    let read = RelationColumns::new(&schema, &rt.name, &table.headers, &table.rows, &[], None);
    if read.columns().next().is_none() {
        return;
    }
    let idx = SchemaIndex::new(&schema);
    let spans = row_spans(table, base);
    let prov_of = |row: usize| {
        let cells: Vec<&Cell> = table.rows[row].iter().flatten().collect();
        let quote = cells.iter().map(|c| c.value.as_str()).collect::<Vec<_>>();
        cell_prov(&cells, base, quote.join(" | "))
    };
    // Values the table pass held already, by row.
    let mut known: HashSet<(String, usize)> = HashSet::new();
    let conflict_of = format!("{}.", rt.name);
    for h in &ir.held {
        if h.fact_type != rt.name && !h.fact_type.starts_with(&conflict_of) {
            continue;
        }
        let property = h.detail.as_ref().and_then(|d| d["property"].as_str());
        let span = h
            .provenance
            .as_ref()
            .and_then(|p| Some((p.char_start?, p.char_end?)));
        if let (Some(p), Some((s, e))) = (property, span) {
            known.extend(row_at(&spans, s, e).map(|row| (p.to_string(), row)));
        }
    }
    let names: HashMap<&str, String> = ir
        .entities
        .iter()
        .filter_map(|e| Some((e.id.as_str(), e.display_name()?)))
        .collect();
    // Rows by the text of two end columns, built once per pair of columns.
    type Rows<'t> = HashMap<(&'t str, &'t str), Vec<usize>>;
    let mut same_ends: HashMap<(usize, usize), Rows> = HashMap::new();
    let mut held: Vec<HeldFact> = Vec::new();
    let mut filled = 0;
    for r in ir
        .relations
        .iter_mut()
        .filter(|r| r.relation_type == rt.name && r.roles.is_empty())
    {
        let Some((s, e)) = first_span(r) else {
            continue;
        };
        let Some(first) = row_at(&spans, s, e) else {
            continue;
        };
        let stated: HashSet<String> = r.properties.keys().cloned().collect();
        let column = |at: &dyn Fn(&Cell) -> bool| {
            table.rows[first]
                .iter()
                .position(|c| c.as_ref().is_some_and(at))
        };
        let ends = column(&|c| c.char_start + base == s)
            .zip(column(&|c| c.char_end + base == e))
            .filter(|(a, b)| a != b);
        let mut rows = vec![first];
        if let Some((a, b)) = ends {
            let text = |row: usize, c: usize| {
                let cell = table.rows[row].get(c)?.as_ref()?;
                Some(cell.value.trim())
            };
            let groups = same_ends.entry((a, b)).or_insert_with(|| {
                let mut g: Rows = HashMap::new();
                for i in 0..table.rows.len() {
                    if let Some(pair) = text(i, a).zip(text(i, b)) {
                        g.entry(pair).or_default().push(i);
                    }
                }
                g
            });
            if let Some(group) = text(first, a)
                .zip(text(first, b))
                .and_then(|p| groups.get(&p))
            {
                rows.extend(group.iter().copied().filter(|&i| i != first));
            }
        }
        let mut origin: HashMap<String, usize> = HashMap::new();
        for row in rows {
            let (values, rejects) = read.read(&idx, &table.rows[row], |p| {
                !stated.contains(p) && !known.contains(&(p.to_string(), row))
            });
            if values.is_empty() && rejects.is_empty() {
                continue;
            }
            let end = |id: &str| names.get(id).cloned().unwrap_or_else(|| id.to_string());
            let name = format!("{} -> {}", end(&r.source_id), end(&r.target_id));
            for x in rejects {
                held.push(held_relation_value(&rt.name, &name, x, Some(prov_of(row))));
            }
            for (p, v) in values {
                match r.properties.get(&p) {
                    None => {
                        origin.insert(p.clone(), row);
                        r.properties.insert(p, v);
                        filled += 1;
                    }
                    Some(old) if same_value(old, &v) => {}
                    Some(old) => {
                        let kept = origin.get(&p).map(|&o| prov_of(o));
                        held.push(conflict_hold(
                            format!("{}.{p}", rt.name),
                            name.clone(),
                            &p,
                            (old.clone(), kept),
                            (v, Some(prov_of(row))),
                        ));
                    }
                }
            }
        }
    }
    let used = filled > 0 || !held.is_empty();
    if used {
        info!(relation = %rt.name, values = filled, held = held.len(), "relation properties read and typed from their table rows");
        forget_unmatched(ir, table, read.columns());
        ir.meta.warnings.extend(idx.unit_warnings());
        ir.meta.warnings.extend(idx.read_warnings());
    }
    ir.held.append(&mut held);
    counts.filled += filled;
}

/// Sets the properties of `rt`'s binary facts from the row each was read from: the row
/// whose cells span the fact's first provenance.
fn fill_binary(
    table: &Table,
    rt: &RelationTypeDef,
    base: usize,
    ir: &mut OntologyIR,
    counts: &mut NaryCounts,
) {
    let props = property_columns(table, rt, &HashSet::new());
    if props.is_empty() {
        return;
    }
    let spans = row_spans(table, base);
    let mut filled = 0;
    for r in ir
        .relations
        .iter_mut()
        .filter(|r| r.relation_type == rt.name && r.roles.is_empty())
    {
        let Some(i) = first_span(r).and_then(|(s, e)| row_at(&spans, s, e)) else {
            continue;
        };
        for (pname, col) in &props {
            if r.properties.contains_key(pname) {
                continue;
            }
            if let Some(c) = table.rows[i]
                .get(*col)
                .and_then(Option::as_ref)
                .filter(|c| !c.value.trim().is_empty())
            {
                r.properties
                    .insert(pname.clone(), typed(&c.value, &rt.properties[pname]));
                filled += 1;
            }
        }
    }
    if filled > 0 {
        info!(relation = %rt.name, values = filled, "relation properties read from their table rows");
        forget_unmatched(ir, table, props.iter().map(|(_, c)| *c));
    }
    counts.filled += filled;
}

/// Columns of `table` for `rt`: role name -> column, property name -> column.
struct Columns {
    roles: Vec<(String, Option<usize>)>,
    props: Vec<(String, usize)>,
}

fn columns(table: &Table, rt: &RelationTypeDef, schema: &OntologySchema) -> Option<Columns> {
    let headers: Vec<String> = table.headers.iter().map(|h| key(h)).collect();
    let find = |names: &[String]| -> Option<usize> {
        let wanted: Vec<String> = names
            .iter()
            .map(|n| key(n))
            .filter(|k| !k.is_empty())
            .collect();
        headers.iter().position(|h| wanted.contains(h))
    };
    let mut roles = Vec::with_capacity(rt.roles.len());
    let mut used: HashSet<usize> = HashSet::new();
    for role in &rt.roles {
        let mut names = vec![role.name.clone()];
        let shared = rt
            .roles
            .iter()
            .filter(|r| r.role_type == role.role_type)
            .count()
            > 1;
        if !shared {
            names.push(role.role_type.clone());
            if let Some(et) = schema
                .entity_types
                .iter()
                .find(|e| e.name == role.role_type)
            {
                names.extend(et.synonyms.iter().cloned());
            }
        }
        let col = find(&names[..1])
            .or_else(|| find(&names))
            .filter(|c| used.insert(*c));
        if col.is_none() && role.required {
            debug!(relation = %rt.name, role = %role.name, "n-ary relation: table has no column for a required role");
            return None;
        }
        roles.push((role.name.clone(), col));
    }
    if roles.iter().filter(|(_, c)| c.is_some()).count() < 2 {
        return None;
    }
    let props = property_columns(table, rt, &used);
    Some(Columns { roles, props })
}

/// A cell's value as the property's type: numbers and booleans typed, the rest as text.
fn typed(v: &str, p: &PropertyDef) -> Value {
    let t = v.trim();
    match p.prop_type.as_str() {
        "integer" => t
            .parse::<i64>()
            .map(Value::from)
            .unwrap_or_else(|_| Value::from(t)),
        "number" => crate::pipeline::schema_driven::read_number(t, false)
            .map(|(n, _)| json!(n))
            .unwrap_or_else(|| Value::from(t)),
        "boolean" => match t.to_ascii_lowercase().as_str() {
            "true" | "yes" | "y" | "1" => Value::Bool(true),
            "false" | "no" | "n" | "0" => Value::Bool(false),
            _ => Value::from(t),
        },
        _ => Value::from(t),
    }
}

/// The entity types `ty` stands for: itself and its subtypes.
fn types_under<'a>(schema: &'a OntologySchema, ty: &str) -> Vec<&'a str> {
    schema
        .entity_types
        .iter()
        .filter(|e| schema.is_a(&e.name, ty))
        .map(|e| e.name.as_str())
        .collect()
}

/// Next free number after `prefix` among `ids` (`ent_7` -> 8).
fn next_id<'a>(ids: impl Iterator<Item = &'a str>, prefix: &str) -> usize {
    ids.filter_map(|id| id.strip_prefix(prefix)?.parse::<usize>().ok())
        .max()
        .unwrap_or(0)
        + 1
}

/// Finds entities by type and lower-cased name, key or alias.
struct Index {
    by_name: HashMap<(String, String), String>,
    next_ent: usize,
}

impl Index {
    fn new(ir: &OntologyIR) -> Self {
        let mut by_name = HashMap::new();
        for e in &ir.entities {
            let keys = ir
                .schema
                .entity_types
                .iter()
                .find(|t| t.name == e.entity_type)
                .map(|t| t.keys.clone())
                .unwrap_or_default();
            let mut names: Vec<String> = e.aliases.clone();
            for k in std::iter::once("name".to_string()).chain(keys) {
                if let Some(v) = e.properties.get(&k) {
                    names.push(crate::serializer::value_text(v));
                }
            }
            for n in names {
                by_name
                    .entry((e.entity_type.clone(), key(&n)))
                    .or_insert_with(|| e.id.clone());
            }
        }
        Self {
            by_name,
            next_ent: next_id(ir.entities.iter().map(|e| e.id.as_str()), "ent_"),
        }
    }
}

/// Why a role value has no entity: the row cannot make one of that type.
fn cannot_make(schema: &OntologySchema, ty: &str) -> Option<Vec<String>> {
    let et = schema.entity_types.iter().find(|e| e.name == ty)?;
    let needs: Vec<String> = et
        .properties
        .iter()
        .filter(|(n, p)| p.required && n.as_str() != "name")
        .map(|(n, _)| n.clone())
        .collect();
    (!needs.is_empty()).then_some(needs)
}

/// The part `v` of cell `c`, with its own char offsets (one value of a list cell).
fn sub_cell(c: &Cell, v: &str) -> Cell {
    let at = c
        .value
        .find(v)
        .map(|b| c.value[..b].chars().count())
        .unwrap_or(0);
    let start = c.char_start + at;
    Cell {
        value: v.to_string(),
        char_start: start,
        char_end: start + v.chars().count(),
    }
}

fn cell_prov(cells: &[&Cell], base: usize, evidence: String) -> Provenance {
    Provenance {
        modality: Modality::Text,
        chunk_id: None,
        char_start: cells.iter().map(|c| c.char_start + base).min(),
        char_end: cells.iter().map(|c| c.char_end + base).max(),
        frame_index: None,
        start_ms: None,
        end_ms: None,
        evidence: Some(evidence),
        bbox: None,
        verified: Some(true),
        doc: Default::default(),
    }
}

fn read_table(
    table: &Table,
    rt: &RelationTypeDef,
    base: usize,
    ir: &mut OntologyIR,
    counts: &mut NaryCounts,
) {
    let Some(cols) = columns(table, rt, &ir.schema) else {
        return;
    };
    info!(
        relation = %rt.name,
        roles = cols.roles.iter().filter(|(_, c)| c.is_some()).count(),
        properties = cols.props.len(),
        rows = table.rows.len(),
        "n-ary relation: table columns matched to roles"
    );
    let mut index = Index::new(ir);
    let mut next_rel = next_id(ir.relations.iter().map(|r| r.id.as_str()), "rel_");
    let mut seen: HashSet<String> = HashSet::new();
    let mut pairs: HashSet<(String, String)> = HashSet::new();
    // Cells of a multivalued role split into several entities: (type, whole-cell key, start).
    let mut split_cells: Vec<(String, String, usize)> = Vec::new();
    let sep = rt
        .separator
        .as_deref()
        .map(|s| if s == "newline" { "\n" } else { s });
    for row in &table.rows {
        let cell = |c: Option<usize>| c.and_then(|c| row.get(c)).and_then(Option::as_ref);
        let mut used: Vec<&Cell> = Vec::new();
        let mut roles: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut problem: Option<Value> = None;
        let mut made: Vec<Entity> = Vec::new();
        for (rname, col) in &cols.roles {
            let role = rt.role(rname).expect("role of the relation");
            let c = cell(*col).filter(|c| !c.value.trim().is_empty());
            let values: Vec<&str> = match c {
                Some(c) if role.multivalued => c
                    .value
                    .split(|ch: char| match sep {
                        Some(s) => s.contains(ch),
                        None => ch == ';' || ch == '|',
                    })
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .collect(),
                Some(c) => vec![c.value.trim()],
                None => Vec::new(),
            };
            if let Some(c) = c {
                used.push(c);
                if values.len() > 1 {
                    split_cells.push((role.role_type.clone(), key(&c.value), c.char_start + base));
                }
            }
            let n = values.len() as u64;
            let min = role.min.unwrap_or(u64::from(role.required));
            let max = role.max.or((!role.multivalued).then_some(1));
            if n < min || max.is_some_and(|m| n > m) {
                problem.get_or_insert(json!({
                    "role": rname, "values": values, "min": min, "max": max,
                    "rule": if n == 0 { "required role is empty" } else { "role count" },
                }));
                continue;
            }
            let types = types_under(&ir.schema, &role.role_type);
            for v in values {
                let found = types
                    .iter()
                    .find_map(|t| index.by_name.get(&(t.to_string(), key(v))).cloned());
                let id = match found {
                    Some(id) => id,
                    None => {
                        if let Some(needs) = cannot_make(&ir.schema, &role.role_type) {
                            problem.get_or_insert(json!({
                                "role": rname, "value": v,
                                "rule": format!("no {} entity named so, and the row cannot make one: it needs {}", role.role_type, needs.join(", ")),
                            }));
                            continue;
                        }
                        let id = format!("ent_{}", index.next_ent);
                        index.next_ent += 1;
                        index
                            .by_name
                            .insert((role.role_type.clone(), key(v)), id.clone());
                        let part = sub_cell(c.expect("a value comes from a cell"), v);
                        made.push(Entity {
                            typed_by_source: true,
                            id: id.clone(),
                            entity_type: role.role_type.clone(),
                            properties: BTreeMap::from([("name".to_string(), Value::from(v))]),
                            aliases: Vec::new(),
                            provenance: vec![cell_prov(&[&part], base, v.to_string())],
                            confidence: Some(1.0),
                            lineage: None,
                            status: None,
                            retracted_reason: None,
                        });
                        id
                    }
                };
                roles.entry(rname.clone()).or_default().push(id);
            }
        }
        let mut properties: BTreeMap<String, Value> = BTreeMap::new();
        for (pname, col) in &cols.props {
            if let Some(c) = cell(Some(*col)).filter(|c| !c.value.trim().is_empty()) {
                properties.insert(pname.clone(), typed(&c.value, &rt.properties[pname]));
                used.push(c);
            }
        }
        if problem.is_none() {
            if let Some(p) = rt
                .properties
                .iter()
                .find(|(n, p)| p.required && !properties.contains_key(*n))
            {
                problem = Some(json!({"property": p.0, "rule": "required property is empty"}));
            }
        }
        used.sort_by_key(|c| c.char_start);
        let evidence = used
            .iter()
            .map(|c| c.value.as_str())
            .collect::<Vec<_>>()
            .join(" | ");
        let prov = cell_prov(&used, base, evidence.clone());
        let end = |i: usize| -> Option<&String> {
            rt.roles
                .get(i)
                .and_then(|r| roles.get(&r.name))
                .and_then(|ids| ids.first())
        };
        let ends = (end(0).cloned(), end(1).cloned());
        let (Some(source_id), Some(target_id), None) = (ends.0.clone(), ends.1.clone(), &problem)
        else {
            // Entities the row made for a fact it cannot state are not kept either.
            let mut detail =
                problem.unwrap_or_else(|| json!({"rule": "the first two roles name no entity"}));
            detail["roles"] = json!(roles);
            ir.held.push(HeldFact {
                kind: "relation".into(),
                fact_type: rt.name.clone(),
                name: evidence,
                reason: HeldReason::SchemaViolation,
                confidence: Some(1.0),
                provenance: Some(prov),
                detail: Some(detail),
                ends: HeldEnds {
                    source_id: ends.0.filter(|id| !made.iter().any(|e| e.id == *id)),
                    target_id: ends.1.filter(|id| !made.iter().any(|e| e.id == *id)),
                    source_type: Some(rt.source.clone()),
                    target_type: Some(rt.target.clone()),
                    source_name: None,
                    target_name: None,
                },
            });
            for e in &made {
                index.by_name.retain(|_, id| *id != e.id);
            }
            counts.held += 1;
            continue;
        };
        let fact_key = serde_json::to_string(&(&roles, &properties)).unwrap_or_default();
        if !seen.insert(fact_key) {
            continue;
        }
        counts.entities += made.len();
        ir.entities.extend(made);
        pairs.insert((source_id.clone(), target_id.clone()));
        ir.relations.push(Relation {
            id: format!("rel_{next_rel}"),
            relation_type: rt.name.clone(),
            source_id,
            target_id,
            roles,
            properties,
            provenance: vec![prov],
            confidence: Some(1.0),
            lineage: None,
            status: None,
            retracted_reason: None,
        });
        next_rel += 1;
        counts.facts += 1;
    }
    let before = ir.relations.len();
    ir.relations.retain(|r| {
        !(r.relation_type == rt.name
            && r.roles.is_empty()
            && pairs.contains(&(r.source_id.clone(), r.target_id.clone())))
    });
    counts.replaced += before - ir.relations.len();
    drop_whole_cell_entities(ir, &split_cells);
    // The columns are read now: a table pass that found no type for them was wrong.
    let cols_read = cols
        .roles
        .iter()
        .filter_map(|(_, c)| *c)
        .chain(cols.props.iter().map(|(_, c)| *c));
    forget_unmatched(ir, table, cols_read);
}

/// Drops an entity a table pass made from a whole multivalued role cell
/// (`Ibuprofen; Omeprazole` as one drug) once the cell is read as several entities, when
/// no relation uses it.
fn drop_whole_cell_entities(ir: &mut OntologyIR, cells: &[(String, String, usize)]) {
    if cells.is_empty() {
        return;
    }
    let linked: HashSet<&str> = ir
        .relations
        .iter()
        .flat_map(|r| {
            [r.source_id.as_str(), r.target_id.as_str()]
                .into_iter()
                .chain(r.roles.values().flatten().map(String::as_str))
        })
        .collect();
    let stale: HashSet<String> = ir
        .entities
        .iter()
        .filter(|e| !linked.contains(e.id.as_str()))
        .filter(|e| {
            let name = e.properties.get("name").map(crate::serializer::value_text);
            cells.iter().any(|(ty, k, start)| {
                *ty == e.entity_type
                    && name.as_deref().is_some_and(|n| key(n) == *k)
                    && e.provenance.iter().any(|p| p.char_start == Some(*start))
            })
        })
        .map(|e| e.id.clone())
        .collect();
    if !stale.is_empty() {
        debug!(
            entities = stale.len(),
            "n-ary relation: entities of whole multivalued cells dropped"
        );
        ir.entities.retain(|e| !stale.contains(&e.id));
    }
}

#[cfg(test)]
mod tests {
    use super::key;

    #[test]
    fn header_keys_ignore_case_spaces_and_marks() {
        assert_eq!(key("Prescriber_Name"), "prescribername");
        assert_eq!(key(" drug-id "), "drugid");
    }
}
