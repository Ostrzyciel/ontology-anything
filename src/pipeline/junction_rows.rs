//! Junction tables of a database (SQLite, SQL dumps) under the caller's schema.
//!
//! The database readers make every row an entity and every foreign key an edge, so a row of
//! `enrollments` is an `Enrollment` with `HAS_STUDENT` and `HAS_COURSE`. When the schema
//! has no `Enrollment` but has one relation between Student and Course, the row *is* that
//! relation: the entity and its two edges become one relation with the row's other columns
//! as its properties and the row as its evidence.
//!
//! Foreign keys say which columns are the ends. A database without them is read by the
//! rules for files ([`junction`]): a column that holds one type's key names that type.
//! Tables another table points at are entities and are left alone, and so is every table
//! whose relation is not settled, which a warning then names.

use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use tracing::{info, warn};

use super::deterministic::schema_entity;
use crate::ir::{conflict_hold, Entity, HeldFact, Relation};
use crate::pipeline::grounded_v2::structured::header_match::{
    junction::{self, single_key},
    unmatched_warning,
};
use crate::pipeline::grounded_v2::structured::Cell;
use crate::pipeline::schema_driven::record_table::RelationColumns;
use crate::pipeline::schema_driven::{held_relation_value, merge_relation_properties, SchemaIndex};
use crate::schema::OntologySchema;

/// Properties the readers add to a row that are not columns of it.
const NOT_COLUMNS: &[&str] = &["table", "partition"];
/// Rows read to tell which column a foreign key stands in.
const SAMPLE: usize = 200;

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

/// Turns the rows of junction tables into relations. Returns the warnings.
pub(super) fn fold(
    schema: &OntologySchema,
    entities: &mut Vec<Entity>,
    relations: &mut Vec<Relation>,
    held: &mut Vec<HeldFact>,
) -> Vec<String> {
    // Rows of types the schema lacks, by table.
    let mut unknown: HashMap<&str, bool> = HashMap::new();
    let mut tables: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, e) in entities.iter().enumerate() {
        let ty = e.entity_type.as_str();
        if !*unknown
            .entry(ty)
            .or_insert_with(|| schema_entity(schema, ty).is_none())
        {
            continue;
        }
        let Some(table) = e.properties.get("table").and_then(Value::as_str) else {
            continue;
        };
        let sheet = e.provenance.first().and_then(|p| p.doc.sheet.as_deref());
        if sheet.is_some() {
            tables.entry(table.to_string()).or_default().push(i);
        }
    }
    drop(unknown);
    if tables.is_empty() {
        return Vec::new();
    }

    let at: HashMap<&str, usize> = entities
        .iter()
        .enumerate()
        .map(|(i, e)| (e.id.as_str(), i))
        .collect();
    let rows_of: HashSet<usize> = tables.values().flatten().copied().collect();
    let mut points_at: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut pointed_at: HashSet<usize> = HashSet::new();
    for r in relations.iter() {
        let (Some(&s), Some(&t)) = (at.get(r.source_id.as_str()), at.get(r.target_id.as_str()))
        else {
            continue;
        };
        if rows_of.contains(&s) {
            points_at.entry(s).or_default().push(t);
        }
        if rows_of.contains(&t) {
            pointed_at.insert(t);
        }
    }
    drop(at);
    tables.retain(|_, rows| !rows.iter().any(|r| pointed_at.contains(r)));

    let idx = SchemaIndex::new(schema);
    let mut warnings = Vec::new();
    let mut made = Made::default();
    let mut gone: HashSet<usize> = HashSet::new();
    for (table, rows) in &tables {
        let found = read_table(
            &idx, table, rows, &points_at, entities, &mut made, &mut gone, held,
        );
        warnings.extend(found);
    }
    warnings.extend(idx.unit_warnings());
    warnings.extend(idx.read_warnings());
    if gone.is_empty() {
        return warnings;
    }

    let gone_ids: HashSet<String> = gone.iter().map(|&i| entities[i].id.clone()).collect();
    relations.retain(|r| !gone_ids.contains(&r.source_id));
    relations.append(&mut made.relations);
    let mut i = 0;
    entities.retain(|_| {
        i += 1;
        !gone.contains(&(i - 1))
    });
    entities.append(&mut made.entities);
    warnings
}

#[derive(Default)]
struct Made {
    relations: Vec<Relation>,
    /// `(type, source, target)` -> position in `relations`.
    index: HashMap<(String, String, String), usize>,
    /// Ends no row of their own table states, made from the cell that names them.
    entities: Vec<Entity>,
    /// `(type, key)` -> entity id, filled per type when first needed.
    by_key: HashMap<String, HashMap<String, String>>,
}

impl Made {
    /// The id of the `ty` entity whose key is `value`.
    fn end(
        &mut self,
        schema: &OntologySchema,
        entities: &[Entity],
        ty: &str,
        value: &str,
        row: &Entity,
    ) -> String {
        let key = schema
            .entity_types
            .iter()
            .find(|t| t.name == ty)
            .and_then(|t| single_key(schema, t));
        let known = self.by_key.entry(ty.to_string()).or_insert_with(|| {
            entities
                .iter()
                .filter(|e| schema_entity(schema, &e.entity_type) == Some(ty))
                .filter_map(|e| Some((text(e.properties.get(key?)?), e.id.clone())))
                .collect()
        });
        if let Some(id) = known.get(value) {
            return id.clone();
        }
        // As a file's reference cell does: the cell itself is the evidence.
        let id = format!("{}_end_{}", row.id, self.entities.len() + 1);
        known.insert(value.to_string(), id.clone());
        let mut e = row.clone();
        e.id = id.clone();
        e.entity_type = ty.to_string();
        e.aliases.clear();
        e.properties = BTreeMap::from([("name".to_string(), Value::from(value))]);
        if let Some(k) = key {
            e.properties.insert(k.to_string(), Value::from(value));
        }
        self.entities.push(e);
        id
    }
}

#[allow(clippy::too_many_arguments)]
fn read_table(
    idx: &SchemaIndex,
    table: &str,
    rows: &[usize],
    points_at: &HashMap<usize, Vec<usize>>,
    entities: &[Entity],
    made: &mut Made,
    gone: &mut HashSet<usize>,
    held: &mut Vec<HeldFact>,
) -> Vec<String> {
    let schema = idx.schema();
    let headers = columns(rows, entities);
    let cells: Vec<Vec<Option<Cell>>> = rows
        .iter()
        .map(|&r| {
            headers
                .iter()
                .map(|h| {
                    let value = text(entities[r].properties.get(h).filter(|v| !v.is_null())?);
                    (!value.trim().is_empty()).then_some(Cell {
                        value,
                        char_start: 0,
                        char_end: 0,
                    })
                })
                .collect()
        })
        .collect();
    let keys = foreign_keys(schema, rows, &headers, &cells, points_at, entities);
    let Some(keys) = keys else {
        return Vec::new();
    };
    let Some(j) = junction::detect(schema, &headers, &cells, Some(table), &keys) else {
        return Vec::new();
    };
    let mut warnings = Vec::new();
    for u in j.undecided.iter().filter(|u| !u.relations.is_empty()) {
        let (Some(a), b) = u.columns else { continue };
        let n = cells
            .iter()
            .filter(|r| r[a].is_some() && r[b].is_some())
            .count();
        if n > 0 {
            let w = u.warning(table, &headers, n);
            warn!(table = %table, rows = n, candidates = ?u.relations, "{w}");
            warnings.push(w);
        }
    }
    let ([(rel, s, t)], 2, true) = (j.links.as_slice(), j.ends.len(), j.undecided.is_empty())
    else {
        return warnings;
    };
    let ty_of = |c: usize| {
        j.ends
            .iter()
            .find(|(e, _)| *e == c)
            .map_or("", |(_, ty)| ty.as_str())
    };
    let read = RelationColumns::new(schema, rel, &headers, &cells, &[*s, *t], None);
    let (mut folded, mut one_end) = (0usize, 0usize);
    for (&row, cells) in rows.iter().zip(&cells) {
        let (Some(sc), Some(tc)) = (&cells[*s], &cells[*t]) else {
            one_end += 1;
            continue;
        };
        let e = &entities[row];
        let targets = points_at.get(&row).map_or(&[][..], Vec::as_slice);
        let mut end = |ty: &str, value: &str| {
            // The row the foreign key points at, else the entity with that key.
            let linked = targets.iter().map(|&i| &entities[i]).find(|x| {
                schema_entity(schema, &x.entity_type) == Some(ty)
                    && x.properties.values().any(|v| text(v) == value)
            });
            linked.map_or_else(
                || made.end(schema, entities, ty, value, e),
                |x| x.id.clone(),
            )
        };
        let source = end(ty_of(*s), &sc.value);
        let target = end(ty_of(*t), &tc.value);
        let (properties, rejects) = read.read(idx, cells, |_| true);
        let label = || format!("{} -> {}", sc.value, tc.value);
        let prov = e.provenance.first().cloned();
        for r in rejects {
            held.push(held_relation_value(rel, &label(), r, prov.clone()));
        }
        gone.insert(row);
        folded += 1;
        let key = (rel.clone(), source.clone(), target.clone());
        if let Some(&i) = made.index.get(&key) {
            let known = &mut made.relations[i];
            for c in merge_relation_properties(known, properties, prov.as_ref()) {
                held.push(conflict_hold(
                    format!("{rel}.{}", c.property),
                    label(),
                    &c.property,
                    c.kept,
                    c.dropped,
                ));
            }
            known.provenance.extend(e.provenance.iter().cloned());
            continue;
        }
        made.index.insert(key, made.relations.len());
        made.relations.push(Relation {
            id: format!("rel_{}", e.id),
            relation_type: rel.clone(),
            source_id: source,
            target_id: target,
            roles: Default::default(),
            properties,
            provenance: e.provenance.clone(),
            confidence: e.confidence,
            lineage: None,
            status: None,
            retracted_reason: None,
        });
    }
    if one_end > 0 {
        warnings.push(format!(
            "table \"{table}\": {one_end} of {} rows name only one end of {rel}, so they made no relation",
            rows.len()
        ));
    }
    if folded > 0 {
        let read: HashSet<usize> = read.columns().chain([*s, *t]).collect();
        warnings.extend(
            headers
                .iter()
                .enumerate()
                .filter(|(c, _)| !read.contains(c))
                .map(|(_, h)| unmatched_warning(h)),
        );
    }
    info!(
        table = %table,
        relation = %rel,
        rows = rows.len(),
        folded,
        rows_with_one_end = one_end,
        by_foreign_key = !keys.is_empty(),
        "junction table rows read as relations"
    );
    warnings
}

/// The table's columns. A row's `name` counts only when it is a column: the readers name a
/// row after another column, its key or its number.
fn columns(rows: &[usize], entities: &[Entity]) -> Vec<String> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for &r in rows {
        let e = &entities[r];
        for (k, v) in &e.properties {
            if seen.contains(k.as_str()) || NOT_COLUMNS.contains(&k.as_str()) {
                continue;
            }
            if k == "name" {
                let name = text(v);
                let given = name.starts_with(&format!("{} ", e.entity_type))
                    || e.properties
                        .iter()
                        .any(|(o, v)| o != "name" && text(v).trim() == name);
                if given {
                    continue;
                }
            }
            seen.insert(k);
            out.push(k.clone());
        }
    }
    out
}

/// The columns the rows' foreign keys stand in, each with the schema type it points at.
/// `None` when a foreign key points at a type the schema lacks, or at other than two ends:
/// the row says more than one relation does.
fn foreign_keys(
    schema: &OntologySchema,
    rows: &[usize],
    headers: &[String],
    cells: &[Vec<Option<Cell>>],
    points_at: &HashMap<usize, Vec<usize>>,
    entities: &[Entity],
) -> Option<Vec<(usize, String)>> {
    let mut types: Vec<&str> = Vec::new();
    for t in rows.iter().filter_map(|r| points_at.get(r)).flatten() {
        let ty = schema_entity(schema, &entities[*t].entity_type)?;
        if !types.contains(&ty) {
            types.push(ty);
        }
    }
    let mut out: Vec<(usize, String)> = Vec::new();
    for ty in types {
        let key = schema
            .entity_types
            .iter()
            .find(|t| t.name == ty)
            .and_then(|t| single_key(schema, t));
        // Columns whose filled cells are the key (else any value) of a row this row points
        // at. An empty cell, or a row with no edge, casts no vote. More hits than misses
        // means the column is that end.
        let holding = |only: Option<&str>| -> Vec<usize> {
            (0..headers.len())
                .filter(|&c| {
                    let (mut hits, mut misses) = (0usize, 0usize);
                    for (r, row) in rows.iter().zip(cells).take(SAMPLE) {
                        let (Some(cell), Some(targets)) = (&row[c], points_at.get(r)) else {
                            continue;
                        };
                        let hit = targets
                            .iter()
                            .map(|&t| &entities[t])
                            .filter(|e| schema_entity(schema, &e.entity_type) == Some(ty))
                            .any(|e| {
                                e.properties.iter().any(|(k, v)| {
                                    only.is_none_or(|o| o == k) && text(v) == cell.value
                                })
                            });
                        if hit {
                            hits += 1;
                        } else {
                            misses += 1;
                        }
                    }
                    hits > misses
                })
                .collect()
        };
        let mut cols = key.map(|k| holding(Some(k))).unwrap_or_default();
        if cols.is_empty() {
            cols = holding(None);
        }
        out.extend(cols.into_iter().map(|c| (c, ty.to_string())));
    }
    out.sort();
    (out.is_empty() || out.len() == 2).then_some(out)
}
