use serde::Serialize;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use tracing::warn;

use super::auto_ontology_mcp::{relation_key_name, store_names, StoreNames};
use crate::ir::{Entity, ExtractionMeta, HeldFact, OntologyIR, ProposedExtensions, Relation};
use crate::pipeline::lineage::{TypedBy, TypedByCount, AI_TYPED_WARNING};
use crate::schema::{
    EntityTypeDef, OntologySchema, RelationTypeDef, SavedQuery, SchemaConstraint, SchemaMode,
};

/// The format's name, stated in `meta.contract` so a reader (Meta Ontology Lean, a
/// graph loader) can check what it was handed. `tests/fixtures/property_graph/` keeps an
/// example whose shape `tests/property_graph_contract.rs` pins.
pub const CONTRACT: &str = "ontology-anything-property-graph";
/// Version of that shape, stated in `meta.contract_version`. A new key raises the minor
/// number and keeps every older key; renaming or removing a key raises the major number.
/// 1.1 adds `schema.entity_types[].auto_ontology_mcp`: the table and column names the
/// same input gets in the `auto_ontology_mcp` output. 1.2 adds `source_id`, `target_id`,
/// `source_type`, `target_type`, `source_name` and `target_name` to each `held[]` relation
/// (ids only for ends that are in `entities`). 1.3 adds `status` (`superseded` or
/// `retracted`) and `retracted_reason` to an entity or relation the source corrected or
/// withdrew; a current fact has neither. 1.4 adds `schema.relation_types[].roles` and
/// `relations[].roles` (Meta Ontology Lean MOL-120): an n-ary relation type lists its
/// roles as `{name, type, required, multivalued, min, max}`, and each of its facts maps
/// a role to an entity id, or to a list of ids for a role with several entities
/// (`{"prescriber": "ent_1", "drug": ["ent_3", "ent_4"]}`). `source` / `target` and
/// `source_id` / `target_id` stay, naming the first two roles. A binary relation with
/// properties keeps the 1.3 shape: no `roles`. Keys under `schema` follow the schema
/// file: an optional rule key (`disjoint_with`, a property's `unit`, `same_as`...) is
/// written only when the input schema states it, so it does not change the version;
/// the same holds for `schema.saved_queries` (the saved SQL of an auto-ontology-mcp export).
/// The same holds for `meta` keys that describe the run and appear only when they have
/// something to say (`schema_derived_from`, `schema_not_exported` with the
/// `not_exported` block of a Meta Ontology Lean export as written, `schema_contradictions`
/// with the types and properties no data can fill and the rules behind each, see
/// [`crate::schema::contradictions`], `property_rule_added` with a property `same_as`
/// that adds a rule one side did not state or leaves no possible pair, see
/// [`crate::schema::property_rules`], `source_encoding` and
/// `source_encoding_method` for input that was not UTF-8, `entity_typing` with the
/// counts of an entity-typing run, `same_extent_types` with the entity types whose cases
/// are the same set, see [`SameExtent`]). 1.5 adds `by` to every entity (Meta Ontology
/// Lean MOL-132): `ai:<model>` when a model chose its type, `source` when the source's
/// structure or the user's schema did (see [`TypedBy`]), and `meta.entity_typed_by`
/// (`{"ai": n, "source": m}`) when a model typed one entity or more.
pub const CONTRACT_VERSION: &str = "1.5";

/// `meta` with the contract name and version first, then `same_extent_types` and
/// `entity_typed_by` when the run has something to say in them.
#[derive(Serialize)]
struct Meta<'a> {
    contract: &'static str,
    contract_version: &'static str,
    #[serde(flatten)]
    run: Cow<'a, ExtractionMeta>,
    #[serde(skip_serializing_if = "<[SameExtent]>::is_empty")]
    same_extent_types: Vec<SameExtent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entity_typed_by: Option<TypedByCount>,
}

fn meta<'a>(m: &'a ExtractionMeta, same: Vec<SameExtent>, typed: TypedByCount) -> Meta<'a> {
    let ai_typed = typed.ai > 0;
    let run = if same.is_empty() && !ai_typed {
        Cow::Borrowed(m)
    } else {
        let mut run = m.clone();
        if ai_typed {
            warn!(
                ai = typed.ai,
                source = typed.source,
                "property_graph entity_typed_by: {AI_TYPED_WARNING}"
            );
            if !run.warnings.iter().any(|w| w == AI_TYPED_WARNING) {
                run.warnings.push(AI_TYPED_WARNING.to_string());
            }
        }
        for s in &same {
            let w = s.warning();
            warn!(
                types = %s.types.join(","),
                entities = s.entities,
                told_apart_by = s.told_apart_by.unwrap_or("none"),
                "property_graph same_extent_types: {w}"
            );
            if !run.warnings.contains(&w) {
                run.warnings.push(w);
            }
        }
        Cow::Owned(run)
    };
    Meta {
        contract: CONTRACT,
        contract_version: CONTRACT_VERSION,
        run,
        same_extent_types: same,
        entity_typed_by: ai_typed.then_some(typed),
    }
}

/// One entity as written: its own keys, then `by`.
#[derive(Serialize)]
struct EntityOut<'a> {
    #[serde(flatten)]
    entity: &'a Entity,
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded_at: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    superseded_at: Option<&'a Value>,
    by: TypedBy<'a>,
}

/// The entities with their `by`, and how many a model typed.
struct EntitiesOut<'a> {
    entities: &'a [Entity],
    run: TypedBy<'a>,
}

impl<'a> EntitiesOut<'a> {
    fn new(ir: &'a OntologyIR) -> Self {
        Self {
            entities: &ir.entities,
            run: TypedBy::of_meta(&ir.meta),
        }
    }

    fn by(&self, e: &'a Entity) -> TypedBy<'a> {
        TypedBy::of_entity(e, self.run)
    }

    fn count(&self) -> TypedByCount {
        let mut n = TypedByCount::default();
        for e in self.entities {
            n.add(self.by(e));
        }
        n
    }
}

impl Serialize for EntitiesOut<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.entities.iter().map(|e| EntityOut {
            entity: e,
            recorded_at: e.properties.get("recorded_at"),
            superseded_at: e.properties.get("superseded_at"),
            by: self.by(e),
        }))
    }
}

/// Two entity types whose cases (entities of the type or of a `subclass_of` descendant)
/// are the same non-empty set, while the schema does not say they are one class (same
/// `iri`, or a `same_as` naming the other). Meta Ontology Lean (MOL-129) withholds a
/// 'same' mapping of either as `unconfirmed` / `indistinguishable` when the other, its
/// `rival`, passes every check in its place, unless the rival's definition is weaker: an
/// `iri` or `same_as` on only one of the two (`told_apart_by`) is such a difference.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SameExtent {
    /// The two type names, in name order.
    pub types: [String; 2],
    /// How many entities both types have.
    pub entities: usize,
    /// `iri` or `same_as` when only one of the two has it (`iri` first), else `None`.
    pub told_apart_by: Option<&'static str>,
}

impl SameExtent {
    /// The line said on stderr and in `meta.warnings`.
    pub fn warning(&self) -> String {
        let [a, b] = &self.types;
        let n = self.entities;
        match self.told_apart_by {
            Some(key) => format!(
                "entity types {a} and {b} have the same {n} entities; only the {key} on one \
                 of them tells them apart for Meta Ontology Lean's rival-class check (MOL-129)"
            ),
            None => format!(
                "entity types {a} and {b} have the same {n} entities: Meta Ontology Lean leaves \
                 a 'same' mapping of either as unconfirmed (indistinguishable), since the other \
                 passes every check in its place; one entity of only one of them, or an iri or \
                 same_as on one, tells them apart"
            ),
        }
    }
}

/// Pairs of schema entity types with the same non-empty cases, in name order. An entity
/// has one type and a type one `subclass_of`, so two types share a case only when one is
/// an ancestor of the other, and then the ancestor's cases hold the descendant's: equal
/// counts mean equal sets. One hash lookup per entity, then a walk up each type's chain.
pub fn same_extent_types(schema: &OntologySchema, entities: &[Entity]) -> Vec<SameExtent> {
    if !schema.entity_types.iter().any(|t| t.subclass_of.is_some()) || entities.is_empty() {
        return Vec::new();
    }
    let defs: HashMap<&str, &EntityTypeDef> = schema
        .entity_types
        .iter()
        .map(|t| (t.name.as_str(), t))
        .collect();
    let parent = |t: &str| defs.get(t).and_then(|d| d.subclass_of.as_deref());
    let mut direct: HashMap<&str, usize> = HashMap::new();
    for e in entities {
        *direct.entry(e.entity_type.as_str()).or_default() += 1;
    }
    // Each type's own count goes to every ancestor; a cycle stops at the start.
    let mut extent: HashMap<&str, usize> = HashMap::new();
    for (&t, &n) in &direct {
        let mut cur = Some(t);
        for _ in 0..=defs.len() {
            let Some(c) = cur else { break };
            *extent.entry(c).or_default() += n;
            cur = parent(c).filter(|p| *p != t);
        }
    }
    let mut out = Vec::new();
    for def in &schema.entity_types {
        let child = def.name.as_str();
        let n = extent.get(child).copied().unwrap_or(0);
        if n == 0 {
            continue;
        }
        let mut cur = parent(child);
        for _ in 0..defs.len() {
            let Some(anc) = cur.filter(|a| *a != child) else {
                break;
            };
            let Some(other) = defs.get(anc) else { break };
            if extent.get(anc).copied().unwrap_or(0) != n {
                break;
            }
            if !declared_same(def, other) {
                let mut types = [child.to_string(), anc.to_string()];
                types.sort();
                out.push(SameExtent {
                    types,
                    entities: n,
                    told_apart_by: told_apart_by(def, other),
                });
            }
            cur = parent(anc);
        }
    }
    out.sort_by(|a, b| a.types.cmp(&b.types));
    out.dedup_by(|a, b| a.types == b.types);
    out
}

/// The schema says `a` and `b` are one class: the same `iri`, or a `same_as` of one
/// naming the other's `iri` or name.
fn declared_same(a: &EntityTypeDef, b: &EntityTypeDef) -> bool {
    let names = |x: &EntityTypeDef, y: &EntityTypeDef| {
        x.same_as
            .iter()
            .any(|s| *s == y.name || y.iri.as_deref() == Some(s.as_str()))
    };
    (a.iri.is_some() && a.iri == b.iri) || names(a, b) || names(b, a)
}

fn told_apart_by(a: &EntityTypeDef, b: &EntityTypeDef) -> Option<&'static str> {
    if a.iri.is_some() != b.iri.is_some() {
        Some("iri")
    } else if a.same_as.is_empty() != b.same_as.is_empty() {
        Some("same_as")
    } else {
        None
    }
}

/// One entity type with the store names auto-ontology-mcp gives it.
#[derive(Serialize)]
struct EntityTypeOut<'a> {
    #[serde(flatten)]
    def: &'a EntityTypeDef,
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_ontology_mcp: Option<&'a StoreNames>,
}

/// The schema as written in `property_graph`: [`OntologySchema`] plus, on each entity
/// type, `auto_ontology_mcp: {table, columns}` from [`store_names`], so readers join on
/// the store's real names instead of guessing them.
#[derive(Serialize)]
struct SchemaOut<'a> {
    entity_types: Vec<EntityTypeOut<'a>>,
    relation_types: Cow<'a, [RelationTypeDef]>,
    constraints: &'a [SchemaConstraint],
    #[serde(skip_serializing_if = "<[SavedQuery]>::is_empty")]
    saved_queries: &'a [SavedQuery],
}

fn schema_out<'a>(schema: &'a OntologySchema, names: &'a [StoreNames]) -> SchemaOut<'a> {
    let by_type: HashMap<&str, &StoreNames> =
        names.iter().map(|n| (n.entity_type.as_str(), n)).collect();
    SchemaOut {
        entity_types: schema
            .entity_types
            .iter()
            .map(|def| EntityTypeOut {
                def,
                auto_ontology_mcp: by_type.get(def.name.as_str()).copied(),
            })
            .collect(),
        relation_types: keyed_relations(&schema.relation_types, names),
        constraints: &schema.constraints,
        saved_queries: &schema.saved_queries,
    }
}

/// The relation types, each multi-column key named as auto-ontology-mcp names it
/// (`key_name`) when the schema gave its pairs but no name.
fn keyed_relations<'a>(
    rels: &'a [RelationTypeDef],
    names: &[StoreNames],
) -> Cow<'a, [RelationTypeDef]> {
    if !rels
        .iter()
        .any(|r| !r.key_columns.is_empty() && r.key_name.is_none())
    {
        return Cow::Borrowed(rels);
    }
    Cow::Owned(
        rels.iter()
            .map(|r| {
                let mut r = r.clone();
                if r.key_name.is_none() {
                    r.key_name = relation_key_name(&r, names);
                }
                r
            })
            .collect(),
    )
}

/// Text of a scalar property, so a key stored as a number matches a `name` stored as text.
fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn type_named<'a>(schema: &'a OntologySchema, name: &str) -> Option<&'a EntityTypeDef> {
    schema.entity_types.iter().find(|e| e.name == name)
}

/// True when `ty` or an ancestor declares `name` itself, rather than receiving the
/// synthetic property the OWL reader adds.
fn declares_name(schema: &OntologySchema, ty: &str) -> bool {
    let mut cur = Some(ty);
    for _ in 0..=schema.entity_types.len() {
        let Some(t) = cur else { return false };
        let Some(et) = type_named(schema, t) else {
            return false;
        };
        if et.properties.contains_key("name") && !et.implied_name {
            return true;
        }
        cur = et.subclass_of.as_deref();
    }
    false
}

fn ancestor_declares_name(schema: &OntologySchema, ty: &str) -> bool {
    let Some(start) = type_named(schema, ty) else {
        return false;
    };
    start
        .subclass_of
        .as_deref()
        .is_some_and(|p| declares_name(schema, p))
}

fn keys_of(schema: &OntologySchema, ty: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut cur = Some(ty);
    for _ in 0..=schema.entity_types.len() {
        let Some(t) = cur else { break };
        let Some(et) = type_named(schema, t) else {
            break;
        };
        for k in &et.keys {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
        cur = et.subclass_of.as_deref();
    }
    keys
}

/// Drops a `name` the strict `property_graph` reader would not find in the source file:
/// the type never declares `name`, and the value is the text of another key. The IR the
/// caller still holds is left as it is; merge and record titles keep using it.
fn strip_implied_names(ir: &mut OntologyIR) {
    if ir.meta.schema_mode != SchemaMode::Strict {
        return;
    }
    if !ir.schema.entity_types.iter().any(|e| e.implied_name) {
        return;
    }
    for e in &mut ir.entities {
        if declares_name(&ir.schema, &e.entity_type) {
            continue;
        }
        let Some(name) = e.properties.get("name").and_then(scalar_text) else {
            continue;
        };
        let made_from_key = keys_of(&ir.schema, &e.entity_type).iter().any(|k| {
            k != "name"
                && e.properties.get(k).and_then(scalar_text).as_deref() == Some(name.as_str())
        });
        if made_from_key {
            e.properties.remove("name");
        }
    }
    let drop_name: Vec<String> = ir
        .schema
        .entity_types
        .iter()
        .filter(|et| {
            et.implied_name
                && !ancestor_declares_name(&ir.schema, &et.name)
                && et.keys.iter().any(|k| k != "name")
        })
        .map(|et| et.name.clone())
        .collect();
    for et in &mut ir.schema.entity_types {
        if drop_name.iter().any(|n| n == &et.name) {
            et.properties.remove("name");
        }
    }
}

fn publish(ir: &OntologyIR) -> Cow<'_, OntologyIR> {
    if ir.meta.schema_mode != SchemaMode::Strict
        || !ir.schema.entity_types.iter().any(|e| e.implied_name)
    {
        return Cow::Borrowed(ir);
    }
    let mut owned = ir.clone();
    strip_implied_names(&mut owned);
    Cow::Owned(owned)
}

pub fn serialize(ir: &OntologyIR) -> Value {
    let published = publish(ir);
    let ir = published.as_ref();
    let names = store_names(ir);
    let entities = EntitiesOut::new(ir);
    let mut root = json!({
        "meta": meta(&ir.meta, same_extent_types(&ir.schema, &ir.entities), entities.count()),
        "schema": schema_out(&ir.schema, &names),
        "entities": entities,
        "relations": ir.relations
    });

    if ir.meta.schema_mode == SchemaMode::Hybrid || !ir.proposed_extensions.is_empty() {
        root["proposed_extensions"] = serde_json::to_value(&ir.proposed_extensions)
            .unwrap_or_else(|_| json!({ "entity_types": [], "relation_types": [] }));
    }

    if !ir.held.is_empty() {
        root["held"] = serde_json::to_value(&ir.held).unwrap_or_else(|_| json!([]));
    }

    root
}

/// Same document as [`serialize`], written field by field from borrowed IR parts.
#[derive(Serialize)]
struct Graph<'a> {
    entities: EntitiesOut<'a>,
    #[serde(skip_serializing_if = "<[HeldFact]>::is_empty")]
    held: &'a [HeldFact],
    meta: Meta<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proposed_extensions: Option<&'a ProposedExtensions>,
    relations: &'a [Relation],
    schema: SchemaOut<'a>,
}

pub fn to_vec(ir: &OntologyIR) -> Vec<u8> {
    let published = publish(ir);
    let ir = published.as_ref();
    let show_proposed =
        ir.meta.schema_mode == SchemaMode::Hybrid || !ir.proposed_extensions.is_empty();
    let names = store_names(ir);
    let entities = EntitiesOut::new(ir);
    let typed = entities.count();
    let g = Graph {
        entities,
        held: &ir.held,
        meta: meta(&ir.meta, same_extent_types(&ir.schema, &ir.entities), typed),
        proposed_extensions: show_proposed.then_some(&ir.proposed_extensions),
        relations: &ir.relations,
        schema: schema_out(&ir.schema, &names),
    };
    serde_json::to_vec(&g).unwrap_or_default()
}

/// Bytes `v` takes as compact JSON, counted without keeping them.
fn json_len<T: Serialize>(v: &T) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0);
    let _ = serde_json::to_writer(&mut c, v);
    c.0
}

/// About how many bytes `items` take as a JSON array, from up to 64 evenly spread items.
fn sampled_len<T>(items: &[T], len: impl Fn(&T) -> usize) -> usize {
    const SAMPLE: usize = 64;
    if items.is_empty() {
        return 2;
    }
    let k = items.len().min(SAMPLE);
    let step = items.len() / k;
    let sampled: usize = (0..k).map(|j| len(&items[j * step])).sum();
    sampled / k * items.len() + items.len() + 2
}

/// Consumes `ir` and writes JSON progressively while dropping `entities` and `relations`
/// as soon as each section is serialized, avoiding peak heap coexistence of full IR + JSON.
pub fn to_vec_consuming(ir: OntologyIR) -> Vec<u8> {
    to_vec_consuming_with_lineage(ir, None)
}

/// Like [`to_vec_consuming`], optionally stamping missing per-fact `lineage` on the fly
/// right before each entity/relation is serialized and dropped.
pub fn to_vec_consuming_with_lineage(
    mut ir: OntologyIR,
    lineage: Option<&crate::pipeline::lineage::LineageStamp>,
) -> Vec<u8> {
    strip_implied_names(&mut ir);
    // Sized once from a sample of the facts as they will be written: a buffer that grows
    // by doubling copies itself, and each smaller copy stays resident a while.
    let stamped = |l: &Option<Box<crate::ir::FactLineage>>, prov: &[crate::ir::Provenance]| match (
        l, lineage,
    ) {
        (None, Some(stamp)) => Some(stamp.build(prov)),
        _ => None,
    };
    // `,"by":` and its value, about the same for every entity of a run.
    let by_len = 6 + json_len(&lineage.map_or(TypedBy::of_meta(&ir.meta), |s| s.typed_by()));
    let est = sampled_len(&ir.entities, |e| {
        by_len
            + match stamped(&e.lineage, &e.provenance) {
                Some(l) => json_len(&Entity {
                    lineage: Some(Box::new(l)),
                    ..e.clone()
                }),
                None => json_len(e),
            }
    }) + sampled_len(&ir.relations, |r| {
        match stamped(&r.lineage, &r.provenance) {
            Some(l) => json_len(&Relation {
                lineage: Some(Box::new(l)),
                ..r.clone()
            }),
            None => json_len(r),
        }
    }) + 4096;
    let mut out = Vec::with_capacity(est + est / 16);
    // Writing into a `Vec` cannot fail.
    let _ = write_stripped(ir, lineage, &mut out);
    out
}

/// Writes the same document as [`to_vec_consuming_with_lineage`] into `out` while
/// consuming `ir`, so a caller writing to a file never holds the whole document: each
/// fact is dropped once written.
pub fn write_consuming_with_lineage<W: std::io::Write + ?Sized>(
    mut ir: OntologyIR,
    lineage: Option<&crate::pipeline::lineage::LineageStamp>,
    out: &mut W,
) -> std::io::Result<()> {
    strip_implied_names(&mut ir);
    write_stripped(ir, lineage, out)
}

/// Writes facts that get their lineage from a [`LineageStamp`] while they are written.
/// Stamped lineages differ only in `accepted_by`, so each one is serialized once and
/// appended to a fact whose last key it is (no `status`, no `retracted_reason`): the same
/// bytes as stamping the fact and serializing it, without a copy of the lineage per fact.
///
/// [`LineageStamp`]: crate::pipeline::lineage::LineageStamp
struct Stamper<'a> {
    stamp: Option<&'a crate::pipeline::lineage::LineageStamp>,
    by_check: Vec<(&'static str, Vec<u8>)>,
    scratch: Vec<u8>,
}

impl<'a> Stamper<'a> {
    fn new(stamp: Option<&'a crate::pipeline::lineage::LineageStamp>) -> Self {
        Self {
            stamp,
            by_check: Vec::new(),
            scratch: Vec::new(),
        }
    }

    /// The serialized lineage of a fact with provenance `prov`.
    fn lineage(&mut self, prov: &[crate::ir::Provenance]) -> Option<&[u8]> {
        let stamp = self.stamp?;
        let check = stamp.accepted_by(prov);
        let at = match self.by_check.iter().position(|(c, _)| *c == check) {
            Some(at) => at,
            None => {
                let json = serde_json::to_vec(&stamp.build(prov)).ok()?;
                self.by_check.push((check, json));
                self.by_check.len() - 1
            }
        };
        Some(&self.by_check[at].1)
    }

    /// Writes `fact`, stamping it when it has no lineage. `lineage_last` is true when
    /// lineage would be its last key: no `status`, no `retracted_reason`. `tail` writes
    /// keys after the fact's own (an entity's `by`), given the fact as written.
    fn write<T: Serialize, W: std::io::Write + ?Sized>(
        &mut self,
        out: &mut W,
        fact: &mut T,
        lineage_last: bool,
        prov: impl Fn(&T) -> &[crate::ir::Provenance],
        set: impl FnOnce(&mut T, crate::ir::FactLineage),
        has_lineage: bool,
        tail: Option<impl FnOnce(&T, &mut W) -> std::io::Result<()>>,
    ) -> std::io::Result<()> {
        let stamp = self.stamp.filter(|_| !has_lineage);
        let lazy = stamp.is_some() && lineage_last;
        let mut set = Some(set);
        if !lazy {
            if let (Some(stamp), Some(set)) = (stamp, set.take()) {
                set(fact, stamp.build(prov(fact)));
            }
            if tail.is_none() {
                return serde_json::to_writer(&mut *out, fact).map_err(Into::into);
            }
        }
        // The fact without its closing brace, so lineage and `tail` can follow.
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        serde_json::to_writer(&mut scratch, fact)?;
        if lazy {
            let lineage = match scratch.last() {
                Some(b'}') => self.lineage(prov(fact)),
                _ => None,
            };
            match lineage {
                Some(lineage) => {
                    scratch.pop();
                    out.write_all(&scratch)?;
                    if scratch.len() > 1 {
                        out.write_all(b",")?;
                    }
                    out.write_all(b"\"lineage\":")?;
                    out.write_all(lineage)?;
                    scratch.clear();
                    scratch.push(b'}');
                }
                None => {
                    if let (Some(stamp), Some(set)) = (stamp, set.take()) {
                        set(fact, stamp.build(prov(fact)));
                    }
                    scratch.clear();
                    serde_json::to_writer(&mut scratch, fact)?;
                }
            }
        }
        let res = match tail {
            Some(tail) if scratch.last() == Some(&b'}') => {
                scratch.pop();
                out.write_all(&scratch)?;
                tail(fact, out)?;
                out.write_all(b"}")
            }
            _ => out.write_all(&scratch),
        };
        self.scratch = scratch;
        res
    }
}

fn write_stripped<W: std::io::Write + ?Sized>(
    mut ir: OntologyIR,
    lineage: Option<&crate::pipeline::lineage::LineageStamp>,
    out: &mut W,
) -> std::io::Result<()> {
    // Names come from the records' properties, so read them before the records go.
    let names = store_names(&ir);
    let same = same_extent_types(&ir.schema, &ir.entities);
    let mut stamper = Stamper::new(lineage);
    // `by` borrows the model name from the stamp, the fact or the run: nothing per fact.
    let meta_run = TypedBy::of_meta(&ir.meta);
    let stamp_run = lineage.map(|s| s.typed_by()).unwrap_or(meta_run);
    let mut typed = TypedByCount::default();
    out.write_all(b"{\"entities\":[")?;
    for (i, mut e) in std::mem::take(&mut ir.entities).into_iter().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        // As `lineage::stamp` marks them when it stamps in place.
        e.typed_by_source |= lineage.is_some_and(|s| s.reads_source());
        // A reader's `derived_from` is kept: such a fact is stamped through `set`.
        let pending = e.lineage.as_ref().is_some_and(|l| l.is_pending());
        let last = e.status.is_none() && e.retracted_reason.is_none() && !pending;
        let has = e.lineage.is_some() && !pending;
        let typed = &mut typed;
        stamper.write(
            out,
            &mut e,
            last,
            |e: &Entity| &e.provenance,
            |e, mut l| {
                l.derived_from = e.lineage.take().and_then(|o| o.derived_from);
                e.lineage = Some(Box::new(l))
            },
            has,
            Some(|e: &Entity, out: &mut W| {
                // Left unstamped only when its lineage is appended from the stamp.
                let stamped = e.lineage.as_deref().is_some_and(|l| !l.is_pending());
                let by = TypedBy::of_entity(e, if stamped { meta_run } else { stamp_run });
                typed.add(by);
                for key in ["recorded_at", "superseded_at"] {
                    if let Some(value) = e.properties.get(key) {
                        out.write_all(b",")?;
                        serde_json::to_writer(&mut *out, key)?;
                        out.write_all(b":")?;
                        serde_json::to_writer(&mut *out, value)?;
                    }
                }
                out.write_all(b",\"by\":")?;
                serde_json::to_writer(&mut *out, &by).map_err(Into::into)
            }),
        )?;
    }
    out.write_all(b"]")?;

    if !ir.held.is_empty() {
        out.write_all(b",\"held\":[")?;
        for (i, h) in std::mem::take(&mut ir.held).into_iter().enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            serde_json::to_writer(&mut *out, &h)?;
        }
        out.write_all(b"]")?;
    }

    out.write_all(b",\"meta\":")?;
    serde_json::to_writer(&mut *out, &meta(&ir.meta, same, typed))?;

    let show_proposed =
        ir.meta.schema_mode == SchemaMode::Hybrid || !ir.proposed_extensions.is_empty();
    if show_proposed {
        out.write_all(b",\"proposed_extensions\":")?;
        serde_json::to_writer(&mut *out, &ir.proposed_extensions)?;
    }

    out.write_all(b",\"relations\":[")?;
    for (i, mut r) in std::mem::take(&mut ir.relations).into_iter().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        // A reader's `derived_from` is kept: such a fact is stamped through `set`.
        let pending = r.lineage.as_ref().is_some_and(|l| l.is_pending());
        let last = r.status.is_none() && r.retracted_reason.is_none() && !pending;
        let has = r.lineage.is_some() && !pending;
        stamper.write(
            out,
            &mut r,
            last,
            |r: &Relation| &r.provenance,
            |r, mut l| {
                l.derived_from = r.lineage.take().and_then(|o| o.derived_from);
                r.lineage = Some(Box::new(l))
            },
            has,
            None::<fn(&Relation, &mut W) -> std::io::Result<()>>,
        )?;
    }
    out.write_all(b"]")?;

    out.write_all(b",\"schema\":")?;
    serde_json::to_writer(&mut *out, &schema_out(&ir.schema, &names))?;
    out.write_all(b"}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::lineage::{self, LineageStamp};

    fn ir() -> OntologyIR {
        let fact = |id: &str, verified: bool, extra: serde_json::Value| {
            let mut v = json!({
                "id": id, "type": "Person", "properties": {"name": id},
                "provenance": [{"modality": "text", "evidence": id, "verified": verified}],
                "confidence": 0.9
            });
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            v
        };
        let rel = |id: &str, extra: serde_json::Value| {
            let mut v = json!({
                "id": id, "type": "KNOWS", "source_id": "a", "target_id": "b",
                "properties": {}, "provenance": [{"modality": "text", "verified": true}]
            });
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            v
        };
        serde_json::from_value(json!({
            "meta": {"input_modality": "text", "schema_mode": "auto", "extraction_strategy": "t",
                     "cache_hit": false, "provider": "t", "model_used": "m", "elapsed_ms": 3},
            "schema": {"entity_types": [{"name": "Person"}], "relation_types": []},
            "entities": [
                fact("a", true, json!({})),
                fact("b", false, json!({})),
                fact("c", true, json!({"status": "superseded"})),
                fact("d", false, json!({"status": "retracted", "retracted_reason": "withdrawn"})),
                fact("e", true, json!({"lineage": {"source_blake3": "x", "strategy": "s", "accepted_by": "fuzzy"}})),
                json!({"id": "f", "type": "Person"})
            ],
            "relations": [
                rel("r1", json!({})),
                rel("r2", json!({"status": "superseded"})),
                rel("r3", json!({"lineage": {"source_blake3": "y", "strategy": "s", "accepted_by": "model"}}))
            ]
        }))
        .unwrap()
    }

    /// Every writer gives each entity the same `by` and counts them the same way.
    #[test]
    fn every_writer_writes_the_same_by() {
        let mut ir = ir();
        ir.entities[0].lineage = Some(Box::new(crate::ir::FactLineage {
            models: vec!["deterministic".into()],
            accepted_by: "symbolic_parser".into(),
            ..Default::default()
        }));
        let used = || (vec!["model-a".to_string()], false);
        let stamp = LineageStamp::for_ir(&ir, "abc123", "grounded_v17", used(), false);
        let bys = |doc: &Value| -> Vec<String> {
            doc["entities"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["by"].as_str().unwrap().to_string())
                .collect()
        };
        let mut stamped = ir.clone();
        lineage::stamp(&mut stamped, "abc123", "grounded_v17", used(), false);
        let docs = [
            serialize(&stamped),
            serde_json::from_slice(&to_vec(&stamped)).unwrap(),
            serde_json::from_slice(&to_vec_consuming(stamped.clone())).unwrap(),
            serde_json::from_slice(&to_vec_consuming_with_lineage(ir.clone(), Some(&stamp)))
                .unwrap(),
        ];
        // "e" has its own lineage without models: the run's model names it.
        let want = [
            "source",
            "ai:model-a",
            "ai:model-a",
            "ai:model-a",
            "ai:m",
            "ai:model-a",
        ];
        for doc in &docs {
            assert_eq!(bys(doc), want, "{doc}");
            assert_eq!(
                doc["meta"]["entity_typed_by"],
                json!({"ai": 5, "source": 1})
            );
            let w = doc["meta"]["warnings"].as_array().unwrap();
            assert_eq!(w.iter().filter(|w| *w == AI_TYPED_WARNING).count(), 1);
        }
        // Only `source` entities: no count and no warning.
        let mut table = ir;
        table.meta.model_used = "deterministic".into();
        table.meta.route = Some("deterministic".into());
        for e in &mut table.entities {
            e.lineage = None;
        }
        let doc = serialize(&table);
        assert!(bys(&doc).iter().all(|b| b == "source"));
        assert!(doc["meta"].get("entity_typed_by").is_none());
        assert!(doc["meta"].get("warnings").is_none());
    }

    /// Lineage serialized once per check and appended gives the bytes of a fact stamped
    /// and serialized whole, for facts with and without status, and with their own lineage.
    #[test]
    fn lazily_stamped_lineage_writes_the_bytes_of_a_stamped_fact() {
        for deterministic in [false, true] {
            let ir = ir();
            let used = || (vec!["model-a".to_string()], false);
            let stamp = LineageStamp::for_ir(&ir, "abc123", "grounded_v17", used(), deterministic);
            let lazy = to_vec_consuming_with_lineage(ir.clone(), Some(&stamp));
            let mut eager = ir;
            lineage::stamp(&mut eager, "abc123", "grounded_v17", used(), deterministic);
            let eager = to_vec_consuming(eager);
            assert_eq!(
                String::from_utf8(lazy).unwrap(),
                String::from_utf8(eager).unwrap()
            );
            let mut streamed = Vec::new();
            write_consuming_with_lineage(self::tests::ir(), Some(&stamp), &mut streamed).unwrap();
            assert_eq!(
                streamed,
                to_vec_consuming_with_lineage(self::tests::ir(), Some(&stamp))
            );
        }
    }
}
