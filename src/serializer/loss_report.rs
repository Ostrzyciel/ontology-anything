//! Semantic preservation verification and `loss_report` generation across output
//! formats (`property_graph`, `json_ld`, `turtle`, `auto_ontology_mcp`, `neo4j_csv`,
//! `graphml`, `mermaid`) (Task 9). For `neo4j_csv`, the `ogs` section counts the schema
//! features its `schema.ogs.json` model keeps, read back from that file.
//!
//! Provenance, temporal qualifiers and inheritance are counted fact by fact: the report
//! takes every distinct source location and quote each fact has in the IR, reads the
//! serialized output back (JSON formats by structure, text formats fact by fact) and
//! says how many of them survived (`kept` of `total`). A format that drops one location
//! of one fact is not lossless.
//!
//! A superseded or retracted fact counts as kept only when the output does not read it
//! as current: Turtle and JSON-LD are read back for a direct triple (edge) of each such
//! relation, which RDF takes as current whatever an `rdf:Statement` about it says. Schema
//! rules count as kept only when the format's own readers read them: a rule that only a
//! side block holds (`extensions.custom.ontology_anything` of a Neo4j OGS model, the
//! JSON-LD `schema` literal) is listed in `losses` with `info` severity and a reason that
//! names the block, and the run's `meta` never counts. Meta Ontology Lean's
//! `meta-ontology oa-loss` (MOL-122, meta-ontology-lean bb1b0c3f) checks these claims
//! against its own readers.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

use crate::ir::{stable_id_map, stable_relation_id, OntologyIR, Provenance};
use crate::pipeline::resolver::to_snake_case;
use crate::schema::{ConstraintKind, OutputFormat};

use super::{fact_evidences, positional_locators, serialize_ir_with};

/// One semantic feature that could not be represented losslessly in the target format.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LossItem {
    pub feature: String,
    pub count: usize,
    pub severity: String, // "info" | "warning" | "loss"
    pub reason: String,
}

/// How many of the IR's items a serialization kept.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Kept {
    pub kept: usize,
    pub total: usize,
}

impl Kept {
    /// Items the output lost.
    pub fn missing(&self) -> usize {
        self.total.saturating_sub(self.kept)
    }

    pub fn complete(&self) -> bool {
        self.kept >= self.total
    }
}

/// Preservation and conversion-loss audit for one serialization of an [`OntologyIR`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LossReport {
    pub format: String,
    pub lossless: bool,
    /// Every fact with `valid_from`, `valid_until`, `as_of` or `at` kept all of them.
    pub preserves_temporal: bool,
    /// Every schema `subclass_of` link was kept.
    pub preserves_inheritance: bool,
    /// Every source location and every quote of every fact was kept.
    pub preserves_provenance: bool,
    /// Distinct source locations of every fact (a bare modality such as `text` is no
    /// location and is not counted).
    #[serde(default)]
    pub provenance_locators: Kept,
    /// Distinct quotes of every fact that the evidence verifier did not reject.
    #[serde(default)]
    pub provenance_evidence: Kept,
    /// Facts with temporal qualifiers.
    #[serde(default)]
    pub temporal: Kept,
    /// Schema `subclass_of` links of entity and relation types.
    #[serde(default)]
    pub inheritance: Kept,
    /// Superseded and retracted facts whose status the output kept; a format that drops
    /// it shows an old or withdrawn value as current.
    #[serde(default)]
    pub fact_status: Kept,
    pub preserved_features: Vec<String>,
    pub losses: Vec<LossItem>,
    /// The Neo4j OGS model `neo4j_csv` writes beside its CSV files: per schema feature,
    /// how many items it keeps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ogs: Option<OgsReport>,
}

/// What a Neo4j Ontology Graph Specification model kept of the schema.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OgsReport {
    pub file: String,
    pub spec: String,
    /// Every feature's items are all kept (`kept == total`).
    pub lossless: bool,
    /// Per feature: `native` items in Neo4j's own fields, `kept` those plus the ones only
    /// `extensions.custom.ontology_anything` holds (Neo4j itself does not read it).
    pub features: Vec<crate::schema::ogs::OgsFeature>,
}

/// The `schema.ogs.json` text of a `neo4j_csv` output (its envelope or its `files`).
fn ogs_text(output: &Value) -> Option<&str> {
    output
        .get("files")
        .unwrap_or(output)
        .get(super::neo4j_csv::OGS_FILE)
        .and_then(Value::as_str)
}

/// Serializes `ir` into `format` and computes a [`LossReport`] verifying preservation of
/// temporal metadata, inheritance (`subclass_of`), provenance/evidence, and any
/// unrepresentable semantics (such as `held` facts, `proposed_extensions`, or `disjoint_with`).
pub fn serialize_with_loss_report(
    ir: &OntologyIR,
    format: OutputFormat,
    base_iri: Option<&str>,
) -> (Value, LossReport) {
    let val = serialize_ir_with(ir, format, base_iri);
    let report = compute_loss_report(ir, format, &val);
    (val, report)
}

const TEMPORAL_KEYS: [&str; 4] = ["valid_from", "valid_until", "as_of", "at"];

/// What the output says about one fact.
#[derive(Default)]
struct Seen {
    locators: HashSet<String>,
    /// `a; b` lists (Mermaid comments) whose items may hold `;` themselves.
    joined: Vec<String>,
    evidences: HashSet<String>,
    /// Property (attribute, column, predicate) names the fact carries.
    props: HashSet<String>,
    /// The output says whether the fact is superseded or retracted.
    status: bool,
    /// The output also asserts the relation as a plain current triple or edge (Turtle,
    /// JSON-LD), which RDF reads as current whatever its statement says.
    asserted: bool,
}

impl Seen {
    fn has_locator(&self, l: &str) -> bool {
        self.locators.contains(l) || self.joined.iter().any(|j| joined_has(j, l))
    }

    /// Adds the items of a provenance array (`property_graph`, `json_ld`).
    fn add_provenance(&mut self, arr: Option<&Value>) {
        for item in arr.and_then(Value::as_array).into_iter().flatten() {
            if let Ok(p) = serde_json::from_value::<Provenance>(item.clone()) {
                self.locators.insert(p.to_locator());
                if let Some(ev) = p.evidence {
                    self.evidences.insert(ev);
                }
            }
        }
    }

    fn add_list(set: &mut HashSet<String>, json: &str) {
        if let Ok(items) = serde_json::from_str::<Vec<String>>(json) {
            set.extend(items);
        }
    }

    /// One named value of a text format: `locator(s)`, `evidence(s)` or a property.
    fn add_named(&mut self, name: &str, value: &str) {
        match name {
            "locator" => {
                self.locators.insert(value.to_string());
            }
            "locators" => Self::add_list(&mut self.locators, value),
            "evidence" => {
                self.evidences.insert(value.to_string());
            }
            "evidences" => Self::add_list(&mut self.evidences, value),
            _ => {}
        }
        self.props.insert(name.to_string());
    }
}

fn joined_has(list: &str, item: &str) -> bool {
    list == item
        || list.starts_with(&format!("{item}; "))
        || list.ends_with(&format!("; {item}"))
        || list.contains(&format!("; {item}; "))
}

/// The output read back, fact by fact in IR order.
struct Facts {
    ents: Vec<Seen>,
    rels: Vec<Seen>,
    /// `(is relation type, type, parent)` links found in the output's schema.
    links: HashSet<(bool, String, String)>,
    /// Links only a side block holds, which the format's readers skip (`neo4j_csv`:
    /// `extensions.custom.ontology_anything`).
    side_links: HashSet<(bool, String, String)>,
}

impl Facts {
    fn new(ir: &OntologyIR) -> Self {
        Self {
            ents: (0..ir.entities.len()).map(|_| Seen::default()).collect(),
            rels: (0..ir.relations.len()).map(|_| Seen::default()).collect(),
            links: HashSet::new(),
            side_links: HashSet::new(),
        }
    }
}

/// IR indices by id: several entities can share one id (or one stable id).
fn index<'a>(ids: impl Iterator<Item = &'a str>) -> HashMap<&'a str, Vec<usize>> {
    let mut m: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, id) in ids.enumerate() {
        m.entry(id).or_default().push(i);
    }
    m
}

fn text_of(output: &Value) -> Option<&str> {
    output
        .as_str()
        .or_else(|| output.get("content").and_then(Value::as_str))
}

fn read_property_graph(ir: &OntologyIR, v: &Value, f: &mut Facts) {
    let ents = index(ir.entities.iter().map(|e| e.id.as_str()));
    let rels = index(ir.relations.iter().map(|r| r.id.as_str()));
    for (key, by_id, seen) in [
        ("entities", &ents, &mut f.ents),
        ("relations", &rels, &mut f.rels),
    ] {
        for item in v.get(key).and_then(Value::as_array).into_iter().flatten() {
            let Some(idx) = item
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| by_id.get(id))
            else {
                continue;
            };
            for &i in idx {
                seen[i].add_provenance(item.get("provenance"));
                if let Some(props) = item.get("properties").and_then(Value::as_object) {
                    seen[i].props.extend(props.keys().cloned());
                }
                seen[i].status |= item.get("status").is_some();
            }
        }
    }
    for (key, is_rel) in [("entity_types", false), ("relation_types", true)] {
        for t in v
            .pointer(&format!("/schema/{key}"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let (Some(n), Some(p)) = (
                t.get("name").and_then(Value::as_str),
                t.get("subclass_of").and_then(Value::as_str),
            ) {
                f.links.insert((is_rel, n.to_string(), p.to_string()));
            }
        }
    }
}

/// The relation of a JSON-LD statement `@id` (`<base>relation:<id>` or `.../relation/<id>`).
fn statement_relation<'a>(
    iri: &str,
    rels: &'a HashMap<&str, Vec<usize>>,
) -> Option<&'a Vec<usize>> {
    for needle in ["relation:", "relation/"] {
        let mut from = 0;
        while let Some(pos) = iri[from..].find(needle) {
            let start = from + pos + needle.len();
            if let Some(v) = rels.get(&iri[start..]) {
                return Some(v);
            }
            from = start;
        }
    }
    None
}

/// The local name of a JSON-LD `@id`: what follows its last `:`, `#` or `/`.
fn local_name(iri: &str) -> &str {
    iri.rsplit([':', '#', '/']).next().unwrap_or(iri)
}

/// JSON-LD term expansion as far as this crate's documents need it: a context term
/// (`{"@id": ...}` or a string), a `prefix:local` name, an absolute IRI, else `@vocab`.
fn expand_term(ctx: Option<&serde_json::Map<String, Value>>, key: &str) -> String {
    let entry = ctx.and_then(|c| c.get(key));
    if let Some(id) = entry.and_then(|e| e.get("@id").or(Some(e)).and_then(Value::as_str)) {
        return id.to_string();
    }
    if let Some((p, rest)) = key.split_once(':') {
        if let Some(ns) = ctx.and_then(|c| c.get(p)).and_then(Value::as_str) {
            return format!("{ns}{rest}");
        }
        return key.to_string();
    }
    let vocab = ctx
        .and_then(|c| c.get("@vocab"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    format!("{vocab}{key}")
}

/// The `@id` of a JSON-LD reference (`{"@id": ...}`) or a plain string.
fn ref_id(v: &Value) -> Option<&str> {
    v.get("@id").and_then(Value::as_str).or_else(|| v.as_str())
}

/// Whether JSON-LD node `node` states `predicate` with object `object` as a direct edge.
fn json_ld_asserts(
    ctx: Option<&serde_json::Map<String, Value>>,
    node: &serde_json::Map<String, Value>,
    predicate: &str,
    object: &str,
) -> bool {
    node.iter().any(|(k, val)| {
        !k.starts_with('@')
            && expand_term(ctx, k) == predicate
            && match val {
                Value::Array(items) => items.iter().any(|x| ref_id(x) == Some(object)),
                other => ref_id(other) == Some(object),
            }
    })
}

fn read_json_ld(ir: &OntologyIR, v: &Value, f: &mut Facts) {
    let ents = index(ir.entities.iter().map(|e| e.id.as_str()));
    let rels = index(ir.relations.iter().map(|r| r.id.as_str()));
    let ctx = v.get("@context").and_then(Value::as_object);
    let graph: Vec<&serde_json::Map<String, Value>> = v
        .get("@graph")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .collect();
    let by_iri: HashMap<&str, Vec<&serde_json::Map<String, Value>>> = {
        let mut m: HashMap<&str, Vec<_>> = HashMap::new();
        for n in &graph {
            if n.get("@type").and_then(Value::as_str) == Some("rdf:Statement") {
                continue;
            }
            if let Some(id) = n.get("@id").and_then(Value::as_str) {
                m.entry(id).or_default().push(*n);
            }
        }
        m
    };
    for obj in graph {
        let mut asserted = false;
        let targets: Vec<&mut Seen> = if let Some(idx) = obj
            .get("entity_id")
            .and_then(Value::as_str)
            .and_then(|id| ents.get(id))
        {
            let set: HashSet<usize> = idx.iter().copied().collect();
            f.ents
                .iter_mut()
                .enumerate()
                .filter(|(i, _)| set.contains(i))
                .map(|(_, s)| s)
                .collect()
        } else if obj.get("@type").and_then(Value::as_str) == Some("rdf:Statement") {
            let Some(idx) = obj
                .get("@id")
                .and_then(Value::as_str)
                .and_then(|id| statement_relation(id, &rels))
            else {
                continue;
            };
            // The triple this statement is about, also asserted on its subject's node?
            let part = |k: &str| obj.get(k).and_then(ref_id);
            if let (Some(s), Some(p), Some(o)) = (
                part("rdf:subject"),
                part("rdf:predicate"),
                part("rdf:object"),
            ) {
                asserted = by_iri
                    .get(s)
                    .into_iter()
                    .flatten()
                    .any(|n| json_ld_asserts(ctx, n, p, o));
            }
            let set: HashSet<usize> = idx.iter().copied().collect();
            f.rels
                .iter_mut()
                .enumerate()
                .filter(|(i, _)| set.contains(i))
                .map(|(_, s)| s)
                .collect()
        } else {
            if let Some(label) = obj.get("rdfs:label").and_then(Value::as_str) {
                for (key, is_rel) in [("rdfs:subClassOf", false), ("rdfs:subPropertyOf", true)] {
                    let Some(parents) = obj.get(key) else {
                        continue;
                    };
                    let parents = parents
                        .as_array()
                        .map_or_else(|| std::slice::from_ref(parents), Vec::as_slice);
                    for p in parents
                        .iter()
                        .filter_map(|p| p.get("@id").and_then(Value::as_str))
                    {
                        let local = ctx
                            .and_then(|c| c.get("@vocab"))
                            .and_then(Value::as_str)
                            .and_then(|ns| p.strip_prefix(ns))
                            .unwrap_or_else(|| local_name(p));
                        f.links
                            .insert((is_rel, label.to_string(), local.to_string()));
                    }
                }
            }
            continue;
        };
        for seen in targets {
            seen.add_provenance(obj.get("provenance"));
            if let Some(ev) = obj.get("evidence").and_then(Value::as_str) {
                seen.evidences.insert(ev.to_string());
            }
            seen.props.extend(obj.keys().cloned());
            seen.status |= obj.contains_key("fact_status");
            seen.asserted |= asserted;
        }
    }
}

/// `auto_ontology_mcp` rows carry no fact id: the rows of one `records[]` batch line up
/// with the IR's entities of that type, and relations sit in their source's concept.
fn read_aom(ir: &OntologyIR, v: &Value, f: &mut Facts) {
    let mut of_type: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, e) in ir.entities.iter().enumerate() {
        if !e.entity_type.trim().is_empty() {
            of_type.entry(e.entity_type.as_str()).or_default().push(i);
        }
    }
    for batch in v
        .get("records")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(idx) = batch
            .get("entity")
            .and_then(Value::as_str)
            .and_then(|t| of_type.get(t))
        else {
            continue;
        };
        let rows = batch.get("records").and_then(Value::as_array);
        // Current records come first in a batch, superseded and retracted versions after.
        let order = super::auto_ontology_mcp::record_order(ir, idx);
        for (row, &i) in rows.into_iter().flatten().zip(&order) {
            let Some(row) = row.as_object() else { continue };
            let seen = &mut f.ents[i];
            seen.status |= row.contains_key("_status");
            for (k, val) in row {
                let Some(text) = val.as_str() else {
                    seen.props.insert(k.clone());
                    continue;
                };
                match k.as_str() {
                    "_locator" => seen.add_named("locator", text),
                    "_evidence" => seen.add_named("evidence", text),
                    other => seen.add_named(other.trim_start_matches('_'), text),
                }
            }
        }
    }
    // Display names as the serializer gives them: the last entity of an id wins.
    let mut names: HashMap<&str, String> = HashMap::with_capacity(ir.entities.len());
    for e in &ir.entities {
        let name = e
            .display_name()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| e.id.clone());
        names.insert(e.id.as_str(), name);
    }
    let name_of = |id: &str| -> String { names.get(id).cloned().unwrap_or_else(|| id.to_string()) };
    // Concepts: `name`, `description` ("<name> (<type>)"), `locator`, `evidence`, `relations`.
    let concepts: Vec<&Value> = v
        .get("concepts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let mut by_name: HashMap<&str, Vec<&Value>> = HashMap::new();
    for c in &concepts {
        if let Some(n) = c.get("name").and_then(Value::as_str) {
            by_name.entry(n).or_default().push(c);
        }
    }
    for (i, e) in ir.entities.iter().enumerate() {
        let name = name_of(&e.id);
        let description = format!("{name} ({})", e.entity_type);
        for c in by_name.get(name.as_str()).into_iter().flatten() {
            if c.get("description").and_then(Value::as_str) != Some(description.as_str()) {
                continue;
            }
            for key in ["locator", "evidence"] {
                if let Some(t) = c.get(key).and_then(Value::as_str).filter(|t| !t.is_empty()) {
                    f.ents[i].add_named(key, t);
                }
            }
        }
    }
    for (j, r) in ir.relations.iter().enumerate() {
        let verb = super::auto_ontology_mcp::relation_verb(&r.relation_type);
        let target = name_of(&r.target_id);
        let source = name_of(&r.source_id);
        for c in by_name.get(source.as_str()).into_iter().flatten() {
            for entry in c
                .get("relations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if entry.get("relation").and_then(Value::as_str) != Some(verb.as_str())
                    || entry.get("target").and_then(Value::as_str) != Some(target.trim())
                {
                    continue;
                }
                let seen = &mut f.rels[j];
                if let Some(ev) = entry.get("evidence").and_then(Value::as_str) {
                    if !ev.is_empty() {
                        seen.evidences.insert(ev.to_string());
                    }
                }
                if let Some(obj) = entry.as_object() {
                    seen.props.extend(obj.keys().cloned());
                    seen.status |= obj.contains_key("status");
                }
                if let Some(props) = entry.get("properties").and_then(Value::as_object) {
                    seen.props.extend(props.keys().cloned());
                }
            }
        }
    }
    for t in v
        .get("entities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let (Some(n), Some(p)) = (
            t.get("name").and_then(Value::as_str),
            t.pointer("/ontology/subclass_of").and_then(Value::as_str),
        ) {
            f.links.insert((false, n.to_string(), p.to_string()));
        }
    }
    // A relation type's `subclass_of` rides on its source Term as a `relation_type` entry
    // of `define_entity.ontology.constraints`.
    for t in v
        .get("entities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for c in t
            .pointer("/ontology/constraints")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|c| c.get("kind").and_then(Value::as_str) == Some("relation_type"))
        {
            if let (Some(n), Some(p)) = (
                c.get("target").and_then(Value::as_str),
                c.pointer("/params/subclass_of").and_then(Value::as_str),
            ) {
                f.links.insert((true, n.to_string(), p.to_string()));
            }
        }
    }
    for rt in &ir.schema.relation_types {
        let Some(p) = &rt.subclass_of else { continue };
        let term = format!("{} subclass_of {p}", rt.name);
        let found = concepts.iter().any(|c| {
            ["body", "description"].iter().any(|k| {
                c.get(*k)
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.contains(&term))
            })
        });
        if found {
            f.links.insert((true, rt.name.clone(), p.clone()));
        }
    }
}

/// `@prefix <p>: <iri> .` of a Turtle document.
fn turtle_prefix(text: &str, p: &str) -> Option<String> {
    let head = format!("@prefix {p}: <");
    text.lines().find_map(|l| {
        l.trim()
            .strip_prefix(&head)?
            .strip_suffix("> .")
            .map(str::to_string)
    })
}

fn read_turtle(ir: &OntologyIR, text: &str, f: &mut Facts) {
    let triples = match crate::schema::turtle::parse_triples(text) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "loss report: Turtle output does not parse");
            return;
        }
    };
    let (Some(ent_ns), Some(rel_ns), Some(oa_ns)) = (
        turtle_prefix(text, "ent"),
        turtle_prefix(text, "rel"),
        turtle_prefix(text, "oa"),
    ) else {
        tracing::warn!("loss report: Turtle output lacks the ent:, rel: or oa: prefix");
        return;
    };
    let local = super::turtle::local;
    let ids = stable_id_map(ir);
    let stable = |id: &str| ids.get(id).cloned().unwrap_or_else(|| id.to_string());
    let mut subjects: HashMap<String, Vec<(bool, usize)>> = HashMap::new();
    for (i, e) in ir.entities.iter().enumerate() {
        let s = format!("{ent_ns}{}", local(&stable(&e.id)));
        subjects.entry(s).or_default().push((false, i));
    }
    for (j, r) in ir.relations.iter().enumerate() {
        let rid = stable_relation_id(
            &r.relation_type,
            &stable(&r.source_id),
            &stable(&r.target_id),
        );
        let s = format!("{rel_ns}{}", local(&rid));
        subjects.entry(s).or_default().push((true, j));
    }
    let sub_class = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
    let sub_property = "http://www.w3.org/2000/01/rdf-schema#subPropertyOf";
    // What each statement is about: `rdf:subject`, `rdf:predicate`, `rdf:object`.
    let rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    let mut about: HashMap<&str, [Option<&str>; 3]> = HashMap::new();
    let mut all: HashSet<(&str, &str, &str)> = HashSet::with_capacity(triples.len());
    for (s, p, o) in &triples {
        all.insert((s.as_str(), p.as_str(), o.as_str()));
        let slot = match p.strip_prefix(rdf) {
            Some("subject") => 0,
            Some("predicate") => 1,
            Some("object") => 2,
            _ => continue,
        };
        about.entry(s.as_str()).or_default()[slot] = Some(o.as_str());
    }
    for (stmt, [s, p, o]) in &about {
        let (Some(s), Some(p), Some(o), Some(targets)) = (s, p, o, subjects.get(*stmt)) else {
            continue;
        };
        if all.contains(&(*s, *p, *o)) {
            for &(is_rel, i) in targets {
                if is_rel {
                    f.rels[i].asserted = true;
                }
            }
        }
    }
    for (s, p, o) in &triples {
        if p == sub_class || p == sub_property {
            if let (Some(a), Some(b)) = (s.strip_prefix(&oa_ns), o.strip_prefix(&oa_ns)) {
                f.links
                    .insert((p == sub_property, a.to_string(), b.to_string()));
            }
            continue;
        }
        let (Some(targets), Some(name)) = (subjects.get(s), p.strip_prefix(&oa_ns)) else {
            continue;
        };
        for &(is_rel, i) in targets {
            let seen = if is_rel {
                &mut f.rels[i]
            } else {
                &mut f.ents[i]
            };
            match name {
                "locator" => {
                    seen.locators.insert(o.clone());
                }
                "evidence" => {
                    seen.evidences.insert(o.clone());
                }
                "factStatus" => seen.status = true,
                _ => {}
            }
            seen.props.insert(name.to_string());
        }
    }
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The value of attribute `name` in an XML start tag.
fn xml_attr(tag: &str, name: &str) -> Option<String> {
    let pat = format!(" {name}=\"");
    let i = tag.find(&pat)? + pat.len();
    let j = tag[i..].find('"')?;
    Some(xml_unescape(&tag[i..i + j]))
}

/// One `<node>` or `<edge>`: its element name, id and `(data key, text)` pairs.
type GraphMlElement = (&'static str, String, Vec<(String, String)>);

/// Every `<node>` and `<edge>` in a GraphML document this crate wrote.
fn graphml_elements(text: &str) -> Vec<GraphMlElement> {
    let mut out = Vec::new();
    let mut rest = text;
    loop {
        let next = ["node", "edge"]
            .into_iter()
            .filter_map(|el| rest.find(&format!("<{el} ")).map(|i| (i, el)))
            .min();
        let Some((start, el)) = next else { break };
        let after = &rest[start..];
        let close = format!("</{el}>");
        let Some(tag_end) = after.find('>') else {
            break;
        };
        let tag = &after[..tag_end];
        let (body, consumed) = if tag.ends_with('/') {
            ("", tag_end + 1)
        } else {
            match after.find(&close) {
                Some(end) => (&after[tag_end + 1..end], end + close.len()),
                None => break,
            }
        };
        let mut data = Vec::new();
        let mut b = body;
        while let Some(i) = b.find("<data ") {
            let d = &b[i..];
            let (Some(te), Some(de)) = (d.find('>'), d.find("</data>")) else {
                break;
            };
            if let Some(key) = xml_attr(&d[..te], "key") {
                if de > te {
                    data.push((key, xml_unescape(&d[te + 1..de])));
                }
            }
            b = &d[de + "</data>".len()..];
        }
        if let Some(id) = xml_attr(tag, "id") {
            out.push((el, id, data));
        }
        rest = &after[consumed..];
    }
    out
}

fn read_graphml(ir: &OntologyIR, text: &str, f: &mut Facts) {
    // Key ids to attribute names (`n_locators` -> `locators`, `ep0` -> `valid_from`).
    let mut names: HashMap<String, String> = HashMap::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("<key "))
    {
        if let (Some(id), Some(name)) = (xml_attr(line, "id"), xml_attr(line, "attr.name")) {
            names.insert(id, name);
        }
    }
    let ids = stable_id_map(ir);
    let mut nodes: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, e) in ir.entities.iter().enumerate() {
        if let Some(s) = ids.get(&e.id) {
            nodes.entry(s.as_str()).or_default().push(i);
        }
    }
    // Edge ids as the serializer gives them: the stable relation id, `_2`, `_3`... on repeats.
    let mut edges: HashMap<String, usize> = HashMap::new();
    for (j, r) in ir.relations.iter().enumerate() {
        let (Some(s), Some(t)) = (ids.get(&r.source_id), ids.get(&r.target_id)) else {
            continue;
        };
        let base = stable_relation_id(&r.relation_type, s, t);
        let mut eid = base.clone();
        let mut n = 2;
        while edges.contains_key(&eid) {
            eid = format!("{base}_{n}");
            n += 1;
        }
        edges.insert(eid, j);
    }
    for (el, id, data) in graphml_elements(text) {
        let targets: Vec<&mut Seen> = if el == "node" {
            let Some(idx) = nodes.get(id.as_str()) else {
                continue;
            };
            let set: HashSet<usize> = idx.iter().copied().collect();
            f.ents
                .iter_mut()
                .enumerate()
                .filter(|(i, _)| set.contains(i))
                .map(|(_, s)| s)
                .collect()
        } else {
            let Some(&j) = edges.get(&id) else { continue };
            vec![&mut f.rels[j]]
        };
        for seen in targets {
            for (key, value) in &data {
                let name = names.get(key).map(String::as_str).unwrap_or(key);
                seen.add_named(name, value);
            }
        }
    }
}

/// Rows of an RFC 4180 CSV text (quoted fields, `""` escapes, line breaks in quotes).
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    cell.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                cell.push(c);
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            ',' => row.push(std::mem::take(&mut cell)),
            '\n' => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            '\r' => {}
            c => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows
}

/// `(is relation type, type, parent)` of every `subclass_of` link of a schema.
fn schema_links(s: &crate::schema::OntologySchema) -> HashSet<(bool, String, String)> {
    let ents = s
        .entity_types
        .iter()
        .filter_map(|e| Some((false, e.name.clone(), e.subclass_of.clone()?)));
    let rels = s
        .relation_types
        .iter()
        .filter_map(|r| Some((true, r.name.clone(), r.subclass_of.clone()?)));
    ents.chain(rels).collect()
}

fn read_neo4j(ir: &OntologyIR, v: &Value, f: &mut Facts) {
    // Only Neo4j's own fields count; `extensions.custom.ontology_anything` (which Neo4j
    // does not read) is noted as a side block.
    if let Some(text) = ogs_text(v) {
        if let Ok(native) = crate::schema::ogs::native_schema_from_ogs_text(text) {
            f.links = schema_links(&native);
        }
        if let Ok((full, _)) = crate::schema::ogs::schema_from_ogs_text(text) {
            f.side_links = schema_links(&full)
                .into_iter()
                .filter(|l| !f.links.contains(l))
                .collect();
        }
    }
    let files = v.get("files").unwrap_or(v);
    let file = |name: &str| files.get(name).and_then(Value::as_str).unwrap_or("");
    let ids = stable_id_map(ir);
    let mut nodes: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, e) in ir.entities.iter().enumerate() {
        if let Some(s) = ids.get(&e.id) {
            nodes.entry(s.as_str()).or_default().push(i);
        }
    }
    let mut rels: HashMap<String, Vec<usize>> = HashMap::new();
    for (j, r) in ir.relations.iter().enumerate() {
        if let (Some(s), Some(t)) = (ids.get(&r.source_id), ids.get(&r.target_id)) {
            rels.entry(stable_relation_id(&r.relation_type, s, t))
                .or_default()
                .push(j);
        }
    }
    for (name, id_col, is_rel) in [
        (super::neo4j_csv::NODES_FILE, "id:ID", false),
        (super::neo4j_csv::RELATIONSHIPS_FILE, "id", true),
    ] {
        let rows = parse_csv(file(name));
        let Some((header, rows)) = rows.split_first() else {
            continue;
        };
        let Some(at) = header.iter().position(|h| h == id_col) else {
            continue;
        };
        // `valid_from`, `year:long`, `aliases:string[]` -> the property name.
        let cols: Vec<&str> = header
            .iter()
            .map(|h| h.split(':').next().unwrap_or(""))
            .collect();
        for row in rows {
            let Some(id) = row.get(at) else { continue };
            let idx = if is_rel {
                rels.get(id.as_str())
            } else {
                nodes.get(id.as_str())
            };
            for &i in idx.into_iter().flatten() {
                let seen = if is_rel {
                    &mut f.rels[i]
                } else {
                    &mut f.ents[i]
                };
                for (col, cell) in cols.iter().zip(row) {
                    if !col.is_empty() && !cell.is_empty() {
                        seen.add_named(col, cell);
                    }
                }
            }
        }
    }
}

fn read_mermaid(ir: &OntologyIR, text: &str, f: &mut Facts) {
    use super::mermaid::{comment, node_id};
    let ids = stable_id_map(ir);
    let mut keys: HashMap<String, Vec<(bool, usize)>> = HashMap::new();
    for (i, e) in ir.entities.iter().enumerate() {
        if let Some(s) = ids.get(&e.id) {
            keys.entry(node_id(s)).or_default().push((false, i));
        }
    }
    for (j, r) in ir.relations.iter().enumerate() {
        if let (Some(s), Some(t)) = (ids.get(&r.source_id), ids.get(&r.target_id)) {
            let key = format!(
                "{}-{}->{}",
                node_id(s),
                comment(&r.relation_type),
                node_id(t)
            );
            keys.entry(key).or_default().push((true, j));
        }
    }
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("%% provenance.") else {
            continue;
        };
        // The key is the longest-known prefix before a `: `.
        let mut from = 0;
        while let Some(pos) = rest[from..].find(": ") {
            let cut = from + pos;
            if let Some(targets) = keys.get(&rest[..cut]) {
                let payload = &rest[cut + 2..];
                for &(is_rel, i) in targets {
                    let seen = if is_rel {
                        &mut f.rels[i]
                    } else {
                        &mut f.ents[i]
                    };
                    seen.joined.push(payload.to_string());
                }
                break;
            }
            from = cut + 2;
        }
    }
}

/// Reads `output` back into what it says about each fact of `ir`.
fn read_output(ir: &OntologyIR, format: OutputFormat, output: &Value) -> Facts {
    let mut f = Facts::new(ir);
    match format {
        OutputFormat::PropertyGraph => read_property_graph(ir, output, &mut f),
        OutputFormat::JsonLd => read_json_ld(ir, output, &mut f),
        OutputFormat::AutoOntologyMcp => read_aom(ir, output, &mut f),
        OutputFormat::Neo4jCsv => read_neo4j(ir, output, &mut f),
        OutputFormat::Turtle => {
            if let Some(t) = text_of(output) {
                read_turtle(ir, t, &mut f);
            }
        }
        OutputFormat::GraphMl => {
            if let Some(t) = text_of(output) {
                read_graphml(ir, t, &mut f);
            }
        }
        OutputFormat::Mermaid => {
            if let Some(t) = text_of(output) {
                read_mermaid(ir, t, &mut f);
            }
        }
    }
    f
}

/// Per-fact counts of locators, quotes and temporal qualifiers the output kept.
struct Counts {
    locators: Kept,
    evidence: Kept,
    temporal: Kept,
}

fn count_facts<'a>(
    facts: impl Iterator<
        Item = (
            &'a [Provenance],
            &'a std::collections::BTreeMap<String, Value>,
            &'a Seen,
        ),
    >,
    norm: fn(&str) -> String,
    c: &mut Counts,
) {
    for (prov, props, seen) in facts {
        for l in positional_locators(prov) {
            c.locators.total += 1;
            if seen.has_locator(&norm(&l)) {
                c.locators.kept += 1;
            }
        }
        for ev in fact_evidences(prov) {
            c.evidence.total += 1;
            if seen.evidences.contains(ev) {
                c.evidence.kept += 1;
            }
        }
        let temporal: Vec<&str> = TEMPORAL_KEYS
            .into_iter()
            .filter(|k| props.get(*k).is_some_and(|v| !v.is_null()))
            .collect();
        if !temporal.is_empty() {
            c.temporal.total += 1;
            if temporal.iter().all(|k| seen.props.contains(*k)) {
                c.temporal.kept += 1;
            }
        }
    }
}

/// What a format's readers read of an output, searched for schema rules, and the side
/// block (text, where it is) that only this engine reads back.
struct RuleTexts {
    native: String,
    side: Option<(String, &'static str)>,
}

/// Drops `extensions` blocks at any depth: Neo4j reads none of them.
fn strip_extensions(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.remove("extensions");
            m.values_mut().for_each(strip_extensions);
        }
        Value::Array(a) => a.iter_mut().for_each(strip_extensions),
        _ => {}
    }
}

/// A text format's body without the run's meta: the Turtle `oa:ExtractionRun` block,
/// GraphML graph-level `g_` keys and data, Mermaid `%% meta.` comments.
fn without_meta(format: OutputFormat, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for line in text.lines() {
        let t = line.trim_start();
        let skip = match format {
            OutputFormat::Turtle => {
                if t.starts_with("[] a oa:ExtractionRun") {
                    in_run = true;
                }
                let was = in_run;
                if in_run && t.ends_with(" .") {
                    in_run = false;
                }
                was
            }
            OutputFormat::GraphMl => {
                t.starts_with("<data key=\"g_") || t.starts_with("<key id=\"g_")
            }
            OutputFormat::Mermaid => t.starts_with("%% meta."),
            _ => false,
        };
        if !skip {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The texts the schema-rule checks search (see [`RuleTexts`]). The run's `meta` is never
/// searched: warnings that name a rule are no rule.
fn rule_texts(format: OutputFormat, output: &Value) -> RuleTexts {
    match format {
        OutputFormat::Turtle | OutputFormat::GraphMl | OutputFormat::Mermaid => RuleTexts {
            native: text_of(output)
                .map(|t| without_meta(format, t))
                .unwrap_or_default(),
            side: None,
        },
        OutputFormat::Neo4jCsv => {
            let files = output.get("files").unwrap_or(output);
            let file = |name: &str| files.get(name).and_then(Value::as_str).unwrap_or("");
            let ogs = ogs_text(output).unwrap_or_default();
            let mut native_ogs: Value = serde_json::from_str(ogs).unwrap_or(Value::Null);
            strip_extensions(&mut native_ogs);
            RuleTexts {
                native: [
                    file(super::neo4j_csv::NODES_FILE),
                    file(super::neo4j_csv::RELATIONSHIPS_FILE),
                    &native_ogs.to_string(),
                ]
                .concat(),
                side: Some((
                    ogs.to_string(),
                    "extensions.custom.ontology_anything of schema.ogs.json, which Neo4j does not read",
                )),
            }
        }
        OutputFormat::JsonLd => {
            let (native, side) = json_without(output, "schema");
            RuleTexts {
                native,
                side: side.map(|s| {
                    (
                        s,
                        "the `schema` JSON literal (`@json`), which RDF readers keep as one opaque value",
                    )
                }),
            }
        }
        OutputFormat::PropertyGraph | OutputFormat::AutoOntologyMcp => RuleTexts {
            native: json_without(output, "meta").0,
            side: None,
        },
    }
}

/// `output` as JSON text without its top-level `meta` and `key`, and the text of `key`.
fn json_without(output: &Value, key: &str) -> (String, Option<String>) {
    let Some(m) = output.as_object() else {
        return (output.to_string(), None);
    };
    let mut out = String::from("{");
    for (k, v) in m.iter().filter(|(k, _)| *k != "meta" && *k != key) {
        if out.len() > 1 {
            out.push(',');
        }
        out.push_str(&Value::String(k.clone()).to_string());
        out.push(':');
        out.push_str(&v.to_string());
    }
    out.push('}');
    (out, m.get(key).map(Value::to_string))
}

/// Computes a [`LossReport`] by inspecting both the source `ir` and the serialized `output`
/// (a format's JSON, a text format's envelope, or the bare text of a text format).
pub fn compute_loss_report(ir: &OntologyIR, format: OutputFormat, output: &Value) -> LossReport {
    let fmt = format.as_str();
    // Outputs other than property_graph hold n-ary facts as reified nodes: the facts are
    // compared with the IR they were written from.
    let reified;
    let mut nary_facts = 0;
    let ir = if format != OutputFormat::PropertyGraph
        && ir.schema.relation_types.iter().any(|r| r.is_nary())
    {
        let mut copy = ir.clone();
        nary_facts = super::nary::reify(&mut copy, format);
        reified = copy;
        &reified
    } else {
        ir
    };
    let facts = read_output(ir, format, output);
    let norm: fn(&str) -> String = if format == OutputFormat::Mermaid {
        super::mermaid::comment
    } else {
        str::to_string
    };
    let mut c = Counts {
        locators: Kept::default(),
        evidence: Kept::default(),
        temporal: Kept::default(),
    };
    count_facts(
        ir.entities
            .iter()
            .zip(&facts.ents)
            .map(|(e, s)| (e.provenance.as_slice(), &e.properties, s)),
        norm,
        &mut c,
    );
    count_facts(
        ir.relations
            .iter()
            .zip(&facts.rels)
            .map(|(r, s)| (r.provenance.as_slice(), &r.properties, s)),
        norm,
        &mut c,
    );
    // A superseded or retracted fact is kept when the output says so and does not also
    // assert it as current. A plain triple is fine when a current fact states the same.
    let current: HashSet<(&str, &str, &str)> = ir
        .relations
        .iter()
        .filter(|r| r.status.is_none())
        .map(|r| {
            (
                r.source_id.as_str(),
                r.relation_type.as_str(),
                r.target_id.as_str(),
            )
        })
        .collect();
    let mut fact_status = Kept::default();
    let mut read_as_current = 0usize;
    for (e, seen) in ir.entities.iter().zip(&facts.ents) {
        if e.status.is_some() {
            fact_status.total += 1;
            fact_status.kept += usize::from(seen.status);
        }
    }
    for (r, seen) in ir.relations.iter().zip(&facts.rels) {
        if r.status.is_none() {
            continue;
        }
        fact_status.total += 1;
        let twin = current.contains(&(
            r.source_id.as_str(),
            r.relation_type.as_str(),
            r.target_id.as_str(),
        ));
        if seen.asserted && !twin {
            read_as_current += 1;
            tracing::warn!(
                format = fmt,
                relation = %r.id,
                "loss report: a superseded or retracted relation is also asserted as a current triple"
            );
        } else {
            fact_status.kept += usize::from(seen.status);
        }
    }
    let mut inheritance = Kept::default();
    let mut inheritance_side = 0usize;
    let links = ir
        .schema
        .entity_types
        .iter()
        .filter_map(|e| Some((false, e.name.as_str(), e.subclass_of.as_deref()?)))
        .chain(
            ir.schema
                .relation_types
                .iter()
                .filter_map(|r| Some((true, r.name.as_str(), r.subclass_of.as_deref()?))),
        );
    for (is_rel, name, parent) in links {
        inheritance.total += 1;
        // RDF formats name relation types by their snake_case verb, and percent-encode
        // names that are not plain identifiers.
        let forms = |n: &str| -> Vec<String> {
            let mut v = vec![n.to_string(), super::turtle::local(n)];
            if is_rel {
                let snake = to_snake_case(n);
                v.push(super::turtle::local(&snake));
                v.push(snake);
            }
            v
        };
        let parents = forms(parent);
        let names = forms(name);
        let found_in = |set: &HashSet<(bool, String, String)>| {
            names.iter().any(|n| {
                parents
                    .iter()
                    .any(|p| set.contains(&(is_rel, n.clone(), p.clone())))
            })
        };
        if found_in(&facts.links) {
            inheritance.kept += 1;
        } else if found_in(&facts.side_links) {
            inheritance_side += 1;
        }
    }
    tracing::info!(
        format = fmt,
        locators_kept = c.locators.kept,
        locators_total = c.locators.total,
        evidence_kept = c.evidence.kept,
        evidence_total = c.evidence.total,
        temporal_kept = c.temporal.kept,
        temporal_total = c.temporal.total,
        inheritance_kept = inheritance.kept,
        inheritance_total = inheritance.total,
        inheritance_side_only = inheritance_side,
        status_kept = fact_status.kept,
        status_total = fact_status.total,
        status_read_as_current = read_as_current,
        "loss report: facts counted"
    );

    let ogs_model = (format == OutputFormat::Neo4jCsv)
        .then(|| ogs_text(output))
        .flatten();
    let texts = rule_texts(format, output);
    let disjoint_count = ir
        .schema
        .entity_types
        .iter()
        .filter(|e| !e.disjoint_with.is_empty())
        .count();
    let held_count = ir.held.len();
    let ext_count =
        ir.proposed_extensions.entity_types.len() + ir.proposed_extensions.relation_types.len();

    let mut preserved = Vec::new();
    let mut losses = Vec::new();
    if nary_facts > 0 {
        losses.push(LossItem {
            feature: "n_ary_relations".into(),
            count: nary_facts,
            severity: "info".into(),
            reason: format!(
                "{fmt} has no relation with more than two ends: n-ary facts written as nodes with one relation per role (property_graph keeps `roles`)"
            ),
        });
    }

    // auto-ontology-mcp's `add_records` (cc2456aa) has no field for who typed a record:
    // `_note` and `_evidence` are text and an unknown column is refused. `by: ai:<model>`
    // tells Meta Ontology Lean (MOL-132) a case cannot ground a match, so its loss is said;
    // `source`, the reading of a record without `by`, loses nothing.
    if format == OutputFormat::AutoOntologyMcp {
        let run = crate::pipeline::lineage::TypedBy::of_meta(&ir.meta);
        let ai_typed = ir
            .entities
            .iter()
            .filter(|e| crate::pipeline::lineage::TypedBy::of_entity(e, run).is_ai())
            .count();
        if ai_typed > 0 {
            losses.push(LossItem {
                feature: "entity_typed_by".into(),
                count: ai_typed,
                severity: "info".into(),
                reason: format!(
                    "{fmt} add_records has no field for who typed a record: `by: ai:<model>` of {ai_typed} entit{} typed by a model is left out (property_graph keeps it; the `_note` lineage keeps the models)",
                    if ai_typed == 1 { "y" } else { "ies" }
                ),
            });
        }
    }

    // `auto_ontology_mcp` keeps one `_locator` and one `_evidence` per record by contract:
    // what it cannot carry is a warning of the contract, not a serializer bug.
    let contract = format == OutputFormat::AutoOntologyMcp;
    let severity = if contract { "warning" } else { "loss" };
    let mut check = |feature: &str, k: Kept, reason: String| {
        if k.complete() {
            if k.total > 0 {
                preserved.push(feature.to_string());
            }
        } else {
            tracing::debug!(
                format = fmt,
                feature,
                kept = k.kept,
                total = k.total,
                "loss report: items lost"
            );
            losses.push(LossItem {
                feature: feature.into(),
                count: k.missing(),
                severity: severity.into(),
                reason,
            });
        }
    };
    check(
        "temporal_intervals",
        c.temporal,
        format!(
            "{fmt} format dropped temporal qualifiers (valid_from/valid_until/as_of/at) of {} of {} facts",
            c.temporal.missing(),
            c.temporal.total
        ),
    );
    check(
        "fact_status",
        fact_status,
        if read_as_current > 0 {
            format!(
                "{fmt} format reads {} of {} superseded / retracted facts as current ({read_as_current} asserted as plain triples beside their rdf:Statement)",
                fact_status.missing(),
                fact_status.total
            )
        } else {
            format!(
                "{fmt} format dropped the superseded / retracted status of {} of {} facts, so they read as current",
                fact_status.missing(),
                fact_status.total
            )
        },
    );
    check(
        "inheritance",
        inheritance,
        match (inheritance_side, &texts.side) {
            (n, Some((_, place))) if n > 0 => format!(
                "{fmt} format does not encode {} of {} schema subclass_of / subPropertyOf links in fields its readers read; {n} of them are kept only in {place}",
                inheritance.missing(),
                inheritance.total
            ),
            _ => format!(
                "{fmt} format does not encode {} of {} schema subclass_of / subPropertyOf links",
                inheritance.missing(),
                inheritance.total
            ),
        },
    );
    check(
        "provenance_locators",
        c.locators,
        if contract {
            format!(
                "{fmt} keeps one _locator per record and none per relation by contract: {} of {} source locations are not carried",
                c.locators.missing(),
                c.locators.total
            )
        } else {
            format!(
                "{fmt} format dropped {} of {} source locations of facts",
                c.locators.missing(),
                c.locators.total
            )
        },
    );
    check(
        "provenance_evidence",
        c.evidence,
        if contract {
            format!(
                "{fmt} keeps one evidence quote per record and relation by contract: {} of {} quotes are not carried",
                c.evidence.missing(),
                c.evidence.total
            )
        } else {
            format!(
                "{fmt} format dropped {} of {} verbatim evidence quotes of facts",
                c.evidence.missing(),
                c.evidence.total
            )
        },
    );
    // A temporal, inheritance or status loss is a loss whatever the format.
    for l in &mut losses {
        if matches!(
            l.feature.as_str(),
            "temporal_intervals" | "inheritance" | "fact_status"
        ) {
            l.severity = "loss".into();
        }
    }

    // A rule counts as kept only when the text the format's readers read has it; one only
    // a side block holds is an `info` loss that names the block.
    let mut rule = |feature: &str, count: usize, marks: &[&str], axiom: &str| {
        if count == 0 {
            return;
        }
        let native = marks.iter().any(|m| texts.native.contains(m));
        let side = texts
            .side
            .as_ref()
            .filter(|(t, _)| !native && marks.iter().any(|m| t.contains(m)));
        tracing::debug!(
            format = fmt,
            feature,
            count,
            native,
            side_only = side.is_some(),
            "loss report: rule checked"
        );
        if native {
            preserved.push(feature.into());
        } else if let Some((_, place)) = side {
            losses.push(LossItem {
                feature: feature.into(),
                count,
                severity: "info".into(),
                reason: format!(
                    "{fmt} format does not carry {axiom} in fields its readers read: kept only in {place}"
                ),
            });
        } else {
            losses.push(LossItem {
                feature: feature.into(),
                count,
                severity: "warning".into(),
                reason: format!("{fmt} format does not carry {axiom}"),
            });
        }
    };
    rule(
        "disjoint_with",
        disjoint_count,
        &["\"disjoint_with\"", "disjointWith"],
        "owl:disjointWith axioms",
    );

    // Relation rules: `disjoint_with` on relation types (`owl:propertyDisjointWith`),
    // `property_chain` (`owl:propertyChainAxiom`), `asymmetric` (`owl:AsymmetricProperty`),
    // `symmetric`, `transitive` and `inverse_of` (`owl:SymmetricProperty`,
    // `owl:TransitiveProperty`, `owl:inverseOf`).
    // `auto_ontology_mcp` keeps the rules and `disjoint_with` of a relation type from a
    // concrete entity type on that type's Term, and has no Term for one from any type (`*`):
    // only those are lost, whatever the output's text holds.
    let aom = format == OutputFormat::AutoOntologyMcp;
    let from_any_type = |name: &str| {
        ir.schema
            .relation_types
            .iter()
            .find(|r| r.name == name.trim())
            .is_some_and(|r| {
                let src = r.source.trim();
                src == "*" || !ir.schema.entity_types.iter().any(|e| e.name == src)
            })
    };
    let constraint_count = |kind: ConstraintKind| {
        ir.schema
            .constraints
            .iter()
            .filter(|c| ConstraintKind::parse(&c.kind) == Some(kind))
            .count()
    };
    let relation_rules = [
        (
            "property_disjoint_with",
            ir.schema
                .relation_types
                .iter()
                .filter(|r| !r.disjoint_with.is_empty())
                .count(),
            ["propertyDisjointWith", "\"disjoint_with\""],
            "owl:propertyDisjointWith axioms",
        ),
        (
            "property_chain",
            constraint_count(ConstraintKind::PropertyChain),
            ["propertyChainAxiom", "\"property_chain\""],
            "owl:propertyChainAxiom axioms",
        ),
        (
            "asymmetric",
            constraint_count(ConstraintKind::Asymmetric),
            ["AsymmetricProperty", "\"asymmetric\""],
            "owl:AsymmetricProperty axioms",
        ),
        (
            "reflexive",
            constraint_count(ConstraintKind::Reflexive),
            ["ReflexiveProperty", "\"reflexive\""],
            "owl:ReflexiveProperty axioms",
        ),
        (
            "self",
            constraint_count(ConstraintKind::SelfRelation),
            ["owl:hasSelf", "\"self\""],
            "forward owl:hasSelf axioms",
        ),
        (
            "self_rev",
            constraint_count(ConstraintKind::SelfRev),
            ["owl:hasSelf", "\"self_rev\""],
            "reverse owl:hasSelf axioms",
        ),
        (
            "symmetric",
            constraint_count(ConstraintKind::Symmetric),
            ["SymmetricProperty", "\"symmetric\""],
            "owl:SymmetricProperty axioms",
        ),
        (
            "transitive",
            constraint_count(ConstraintKind::Transitive),
            ["TransitiveProperty", "\"transitive\""],
            "owl:TransitiveProperty axioms",
        ),
        (
            "inverse_of",
            ir.schema.inverse_pairs().len(),
            ["inverseOf", "\"inverse_of\""],
            "owl:inverseOf axioms",
        ),
        // A foreign key over several columns: `key_columns` in the schema, or the
        // `foreign_key` rule `auto_ontology_mcp` keeps on the source Term.
        (
            "composite_keys",
            ir.schema
                .relation_types
                .iter()
                .filter(|r| !r.key_columns.is_empty())
                .count(),
            ["\"key_columns\"", "\"foreign_key\""],
            "the column pairs of multi-column foreign keys",
        ),
    ];
    let lost_from_any_type = |feature: &str| -> Option<usize> {
        let kind = match feature {
            "property_disjoint_with" => {
                return Some(
                    ir.schema
                        .relation_types
                        .iter()
                        .filter(|r| !r.disjoint_with.is_empty() && from_any_type(&r.name))
                        .count(),
                )
            }
            "property_chain" => ConstraintKind::PropertyChain,
            "asymmetric" => ConstraintKind::Asymmetric,
            "reflexive" => ConstraintKind::Reflexive,
            "symmetric" => ConstraintKind::Symmetric,
            "transitive" => ConstraintKind::Transitive,
            _ => return None,
        };
        Some(
            ir.schema
                .constraints
                .iter()
                .filter(|c| ConstraintKind::parse(&c.kind) == Some(kind))
                .filter(|c| from_any_type(&c.target))
                .count(),
        )
    };
    let mut aom_rules: Vec<(&str, usize, usize, &str)> = Vec::new();
    for (feature, count, marks, axiom) in relation_rules {
        match lost_from_any_type(feature).filter(|_| aom && count > 0) {
            Some(lost) => aom_rules.push((feature, count, lost, axiom)),
            None => rule(feature, count, &marks, axiom),
        }
    }
    for (feature, count, lost, axiom) in aom_rules {
        tracing::debug!(
            format = fmt,
            feature,
            count,
            lost,
            "loss report: relation rule on a source Term"
        );
        if lost == 0 {
            preserved.push(feature.into());
        } else {
            losses.push(LossItem {
                feature: feature.into(),
                count: lost,
                severity: "warning".into(),
                reason: format!(
                    "{fmt} format carries {axiom} only for relation types from a concrete entity type: {lost} of {count} are on relation types from any type (*)"
                ),
            });
        }
    }

    // Check held facts preservation
    if held_count > 0 {
        let has_held = texts.native.contains("\"held\"") || texts.native.contains("held_facts");
        if has_held {
            preserved.push("held_facts".into());
        } else {
            losses.push(LossItem {
                feature: "held_facts".into(),
                count: held_count,
                severity: "info".into(),
                reason: format!(
                    "{fmt} format omits withheld/held candidate facts (storage-only projection)"
                ),
            });
        }
    }

    // Check proposed_extensions preservation
    if ext_count > 0 {
        if texts.native.contains("proposed_extensions") {
            preserved.push("proposed_extensions".into());
        } else {
            losses.push(LossItem {
                feature: "proposed_extensions".into(),
                count: ext_count,
                severity: "info".into(),
                reason: format!("{fmt} format does not emit hybrid proposed_extensions"),
            });
        }
    }

    let ogs = ogs_model.map(|text| {
        let features = crate::schema::ogs::feature_counts(&ir.schema, text);
        for feat in features.iter().filter(|x| x.kept < x.total) {
            losses.push(LossItem {
                feature: format!("ogs_{}", feat.feature),
                count: feat.total - feat.kept,
                severity: "loss".into(),
                reason: format!(
                    "{} does not keep {} of {} schema {}",
                    super::neo4j_csv::OGS_FILE,
                    feat.total - feat.kept,
                    feat.total,
                    feat.feature
                ),
            });
        }
        for feat in &features {
            tracing::info!(
                format = fmt,
                feature = %feat.feature,
                kept = feat.kept,
                native = feat.native,
                total = feat.total,
                "loss report: ogs feature counted"
            );
        }
        OgsReport {
            file: super::neo4j_csv::OGS_FILE.to_string(),
            spec: crate::schema::ogs::SPEC.to_string(),
            lossless: features.iter().all(|x| x.kept >= x.total),
            features,
        }
    });
    if format == OutputFormat::Neo4jCsv && ogs.is_none() {
        tracing::warn!("loss report: neo4j_csv output has no schema.ogs.json");
    }

    let lossless = losses.is_empty();
    tracing::info!(
        format = fmt,
        lossless,
        losses = losses.len(),
        "loss report computed"
    );
    LossReport {
        format: fmt.to_string(),
        lossless,
        preserves_temporal: c.temporal.complete(),
        preserves_inheritance: inheritance.complete(),
        preserves_provenance: c.locators.complete() && c.evidence.complete(),
        provenance_locators: c.locators,
        provenance_evidence: c.evidence,
        temporal: c.temporal,
        inheritance,
        fact_status,
        preserved_features: preserved,
        losses,
        ogs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_reader_reads_quotes_and_line_breaks() {
        let rows = parse_csv("a,b\n\"x,1\",\"say \"\"hi\"\"\nok\"\n,\n");
        assert_eq!(rows[0], vec!["a", "b"]);
        assert_eq!(rows[1], vec!["x,1", "say \"hi\"\nok"]);
        assert_eq!(rows[2], vec!["", ""]);
    }

    #[test]
    fn rule_texts_skip_the_runs_meta_and_name_side_blocks() {
        let ttl = "@prefix oa: <urn:x:vocab:> .\n\n[] a oa:ExtractionRun ;\n    oa:warnings \"owl:SymmetricProperty not read\" .\n\noa:knows a owl:ObjectProperty .\n";
        let t = rule_texts(OutputFormat::Turtle, &Value::String(ttl.into()));
        assert!(!t.native.contains("SymmetricProperty"), "{}", t.native);
        assert!(t.native.contains("oa:knows a owl:ObjectProperty"));
        let mmd = "graph LR\n%% meta.warnings: [\"inverseOf\"]\n  n_a --> n_b\n";
        let t = rule_texts(OutputFormat::Mermaid, &Value::String(mmd.into()));
        assert!(!t.native.contains("inverseOf") && t.native.contains("n_a --> n_b"));
        let ld = serde_json::json!({"@graph": [], "meta": {"warnings": ["\"symmetric\""]},
            "schema": {"relation_types": [{"name": "R", "disjoint_with": ["S"]}]}});
        let t = rule_texts(OutputFormat::JsonLd, &ld);
        assert_eq!(t.native, r#"{"@graph":[]}"#);
        let (side, place) = t.side.expect("schema literal");
        assert!(side.contains("\"disjoint_with\"") && place.contains("`schema`"));
    }

    #[test]
    fn joined_lists_match_whole_items_only() {
        assert!(joined_has("page 3; page 9", "page 9"));
        assert!(joined_has("page 3; page 9", "page 3"));
        assert!(!joined_has("page 3; page 9", "page"));
        assert!(joined_has("a; b; c", "b"));
    }
}
