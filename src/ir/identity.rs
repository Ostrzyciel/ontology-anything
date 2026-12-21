//! Same-type entity resolution for schema-driven chunks and document parts.

use super::{Entity, OntologySchema};
use crate::schema::ConstraintKind;
use serde_json::Value;
use std::collections::HashMap;

/// Spacing, case and Unicode form (NFC) do not tell two names apart.
pub(crate) fn normalize(s: &str) -> String {
    super::nfc(s)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn value(e: &Entity, field: &str) -> Option<String> {
    let v = match e.properties.get(field)? {
        Value::Null => return None,
        Value::String(s) => normalize(s),
        other => other.to_string(),
    };
    (!v.is_empty()).then_some(v)
}

/// A name on its own still allows aliases and short forms. In a composite key
/// it is an identifying field like any other.
fn key_sets<'a>(schema: &'a OntologySchema, ty: &str) -> Vec<Vec<&'a str>> {
    let mut sets = Vec::new();
    if let Some(def) = schema.entity_types.iter().find(|t| t.name == ty) {
        if def.keys.iter().any(|k| k != "name") {
            sets.push(def.keys.iter().map(String::as_str).collect());
        }
    }
    for c in &schema.constraints {
        if ConstraintKind::parse(&c.kind) == Some(ConstraintKind::Unique)
            && schema.is_a(ty, c.split_target().0)
        {
            if let Some(p) = c.property().filter(|p| *p != "name") {
                sets.push(vec![p]);
            }
        }
    }
    sets
}

/// Preserve the existing single-key id format. Escape field boundaries so
/// composite values containing separators cannot change the tuple.
pub(super) fn identity(schema: &OntologySchema, e: &Entity) -> Option<String> {
    let escape = |s: &str| {
        s.replace('%', "%25")
            .replace('|', "%7C")
            .replace('=', "%3D")
    };
    key_sets(schema, &e.entity_type)
        .into_iter()
        .find_map(|set| {
            let composite = set.len() > 1;
            set.into_iter()
                .map(|field| {
                    let v = value(e, field)?;
                    Some(if composite {
                        format!("{}={}", escape(field), escape(&v))
                    } else {
                        format!("{field}={v}")
                    })
                })
                .collect::<Option<Vec<_>>>()
                .map(|values| values.join("|"))
        })
}

fn root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// The form names are compared in for `different_from`: case, spacing and punctuation do
/// not tell two individuals apart (`AlexChen`, `Alex Chen`).
pub(crate) fn name_form(name: &str) -> String {
    super::known::normalize_name(name).replace(' ', "")
}

/// Which declared individuals an entity is named after: (constraint, member) pairs.
pub(crate) type Marks = Vec<(usize, usize)>;

/// The schema's `different_from` constraints, indexed by name.
#[derive(Default)]
pub(crate) struct Distinct<'a> {
    schema: Option<&'a OntologySchema>,
    targets: Vec<&'a str>,
    by_name: HashMap<String, Marks>,
}

impl<'a> Distinct<'a> {
    pub fn new(schema: &'a OntologySchema) -> Self {
        let mut d = Distinct {
            schema: Some(schema),
            ..Default::default()
        };
        for c in &schema.constraints {
            if ConstraintKind::parse(&c.kind) != Some(ConstraintKind::DifferentFrom) {
                continue;
            }
            for (m, name) in c.members().into_iter().enumerate() {
                let marks = d.by_name.entry(name_form(name)).or_default();
                marks.push((d.targets.len(), m));
            }
            d.targets.push(c.split_target().0);
        }
        d
    }

    /// The members the names of one entity of type `ty` stand for.
    pub fn marks<S: AsRef<str>>(&self, ty: &str, names: impl IntoIterator<Item = S>) -> Marks {
        let mut out = Marks::new();
        let Some(schema) = self.schema.filter(|_| !self.by_name.is_empty()) else {
            return out;
        };
        for name in names {
            for mark in self
                .by_name
                .get(&name_form(name.as_ref()))
                .into_iter()
                .flatten()
            {
                let target = self.targets[mark.0];
                if !out.contains(mark) && (schema.is_a(ty, target) || schema.is_a(target, ty)) {
                    out.push(*mark);
                }
            }
        }
        out
    }

    pub fn marks_of(&self, e: &Entity) -> Marks {
        self.marks(
            &e.entity_type,
            e.display_name()
                .into_iter()
                .chain(e.aliases.iter().cloned()),
        )
    }
}

/// What an entity is known to be: a key field's value, or a member of a `different_from`
/// constraint. Two values of one trait rule a merge out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Trait<'a> {
    Field(&'a str),
    Member(usize),
}

pub(crate) struct Groups<'a> {
    pub roots: Vec<usize>,
    // Keep partial fields as vetoes, never as evidence of a complete key.
    fields: Vec<Vec<(Trait<'a>, String)>>,
}

impl<'a> Groups<'a> {
    pub fn new<'e>(
        schema: &'a OntologySchema,
        entities: impl IntoIterator<Item = &'e Entity>,
    ) -> Self {
        let entities = entities.into_iter();
        let distinct = Distinct::new(schema);
        let mut defs = HashMap::new();
        let mut strong = HashMap::new();
        let mut names: HashMap<(&str, String), Vec<usize>> = HashMap::new();
        let mut by_key = Vec::new();
        let mut by_name = Vec::new();
        let mut fields = Vec::with_capacity(entities.size_hint().0);
        for (i, e) in entities.enumerate() {
            let ty = e.entity_type.as_str();
            let sets = defs.entry(ty).or_insert_with(|| key_sets(schema, ty));
            let mut known = Vec::new();
            for (k, set) in sets.iter().enumerate() {
                let mut values = Vec::with_capacity(set.len());
                for &p in set {
                    if let Some(v) = value(e, p) {
                        known.push((Trait::Field(p), v.clone()));
                        values.push(v);
                    }
                }
                if values.len() == set.len() {
                    if let Some(j) = strong.insert((ty, k, values), i) {
                        by_key.push((i, j));
                    }
                }
            }
            let marks = distinct.marks_of(e);
            known.extend(
                marks
                    .iter()
                    .map(|(c, m)| (Trait::Member(*c), m.to_string())),
            );
            fields.push(known);
            for name in e.display_name().iter().chain(&e.aliases) {
                let name = normalize(name);
                if !name.is_empty() {
                    let bucket = names.entry((ty, name)).or_default();
                    if bucket.last() != Some(&i) {
                        bucket.push(i);
                    }
                }
            }
        }
        drop(strong);
        for bucket in names.into_values() {
            if bucket.len() < 2 {
                continue;
            }
            let first = bucket[0];
            // If the bucket contains a member whose fields conflict with `first`, link
            // every member to both `first` and that conflicting representative so an
            // unkeyed homonym is connected to both sides and never picks one arbitrarily.
            let conflict_rep = bucket[1..].iter().copied().find(|&j| {
                fields[first]
                    .iter()
                    .any(|(p, v)| fields[j].iter().any(|(p2, v2)| p == p2 && v != v2))
            });
            for &i in &bucket[1..] {
                by_name.push((i, first));
                if let Some(rep) = conflict_rep {
                    if i != rep {
                        by_name.push((i, rep));
                    }
                }
            }
        }
        let mut groups = Groups {
            roots: (0..fields.len()).collect(),
            fields,
        };
        groups.join(by_key);
        groups.join(by_name);
        groups
    }

    /// Validate a whole connected component before accepting weaker links.
    /// Otherwise an unkeyed mention between two homonyms would attach to
    /// whichever one happened to be processed first.
    ///
    /// Links whose two existing groups already have conflicting key fields are
    /// dropped before forming components so an invalid pair cannot poison an
    /// unrelated, unambiguous single-candidate link into one of those groups.
    pub fn join(&mut self, links: Vec<(usize, usize)>) {
        if links.is_empty() {
            return;
        }
        let mut cur_fields: HashMap<usize, Vec<(Trait<'a>, &String)>> = HashMap::new();
        for (i, fields) in self.fields.iter().enumerate() {
            if fields.is_empty() {
                continue;
            }
            let r = root(&mut self.roots, i);
            self.roots[i] = r;
            let entry = cur_fields.entry(r).or_default();
            for (p, v) in fields {
                entry.push((*p, v));
            }
        }
        let directly_conflicts = |ra: usize, rb: usize| -> bool {
            if ra == rb {
                return false;
            }
            let (Some(fa), Some(fb)) = (cur_fields.get(&ra), cur_fields.get(&rb)) else {
                return false;
            };
            fa.iter()
                .any(|(pa, va)| fb.iter().any(|(pb, vb)| pa == pb && va != vb))
        };
        let mut proposed = self.roots.clone();
        for (i, j) in links {
            let (ra, rb) = (root(&mut self.roots, i), root(&mut self.roots, j));
            if directly_conflicts(ra, rb) {
                continue;
            }
            let (a, b) = (root(&mut proposed, i), root(&mut proposed, j));
            proposed[a.max(b)] = a.min(b);
        }
        let mut conflicts = vec![false; proposed.len()];
        let mut known = HashMap::new();
        for (i, fields) in self.fields.iter().enumerate() {
            let r = root(&mut proposed, i);
            proposed[i] = r;
            for (p, v) in fields {
                if known.insert((r, p), v).is_some_and(|prev| prev != v) {
                    conflicts[r] = true;
                }
            }
        }
        for (old, new) in self.roots.iter_mut().zip(proposed) {
            if !conflicts[new] {
                *old = new;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{merge_parts, OntologyIR, ProposedExtensions, SourceMetadata};
    use crate::schema::{EntityTypeDef, PropertyDef, SchemaConstraint};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn make_entity(id: &str, ty: &str, props: &[(&str, &str)], aliases: &[&str]) -> Entity {
        let mut map = BTreeMap::new();
        for (k, v) in props {
            map.insert((*k).to_string(), json!(v));
        }
        Entity {
            typed_by_source: false,
            id: id.to_string(),
            entity_type: ty.to_string(),
            properties: map,
            aliases: aliases.iter().map(|s| (*s).to_string()).collect(),
            provenance: vec![],
            confidence: None,
            lineage: None,
            status: None,
            retracted_reason: None,
        }
    }

    #[test]
    fn unique_name_constraint_still_allows_alias_merge() {
        let mut props = BTreeMap::new();
        props.insert(
            "name".into(),
            PropertyDef {
                prop_type: "string".into(),
                required: true,
                description: None,
                enum_values: None,
                unit: None,
                aliases: Vec::new(),
            },
        );
        let schema = OntologySchema {
            entity_types: vec![EntityTypeDef {
                name: "Product".into(),
                description: None,
                properties: props,
                keys: vec!["name".into()],
                synonyms: vec![],
                iri: None,
                iri_source: None,
                same_as: vec![],
                subclass_of: None,
                disjoint_with: vec![],
                partition_key: Vec::new(),
                implied_name: false,
                related_synonyms: Vec::new(),
                broad_synonyms: Vec::new(),
                narrow_synonyms: Vec::new(),
                label: None,
            }],
            relation_types: vec![],
            constraints: vec![SchemaConstraint {
                kind: "unique".into(),
                target: "Product.name".into(),
                params: Value::Null,
            }],
            saved_queries: Vec::new(),
        };
        let entities = [
            make_entity("p1", "Product", &[("name", "Acme Widget")], &["AW"]),
            make_entity("p2", "Product", &[("name", "AW")], &[]),
        ];
        let groups = Groups::new(&schema, entities.iter());
        assert_eq!(groups.roots[0], groups.roots[1]);
    }

    #[test]
    fn join_does_not_block_unambiguous_keyless_link_when_unrelated_pair_conflicts() {
        let schema = OntologySchema {
            entity_types: vec![EntityTypeDef {
                name: "Employee".into(),
                description: None,
                properties: BTreeMap::new(),
                keys: vec!["employee_id".into()],
                synonyms: vec![],
                iri: None,
                iri_source: None,
                same_as: vec![],
                subclass_of: None,
                disjoint_with: vec![],
                partition_key: Vec::new(),
                implied_name: false,
                related_synonyms: Vec::new(),
                broad_synonyms: Vec::new(),
                narrow_synonyms: Vec::new(),
                label: None,
            }],
            relation_types: vec![],
            constraints: vec![],
            saved_queries: Vec::new(),
        };
        let entities = [
            make_entity(
                "e0",
                "Employee",
                &[("name", "Alex"), ("employee_id", "E1")],
                &[],
            ),
            make_entity(
                "e1",
                "Employee",
                &[("name", "Alex Kim"), ("employee_id", "E2")],
                &[],
            ),
            make_entity("e2", "Employee", &[("name", "Kim")], &[]),
        ];
        let mut groups = Groups::new(&schema, entities.iter());
        // (0, 1) directly conflicts (E1 vs E2), while (2, 1) is an unambiguous keyless link.
        groups.join(vec![(0, 1), (2, 1)]);
        assert_ne!(groups.roots[0], groups.roots[1]);
        assert_eq!(groups.roots[1], groups.roots[2]);

        // Homonym guard still rejects an unkeyed mention linked to both conflicting sides.
        let homonyms = [
            make_entity(
                "h0",
                "Employee",
                &[("name", "John"), ("employee_id", "E1")],
                &[],
            ),
            make_entity(
                "h1",
                "Employee",
                &[("name", "John"), ("employee_id", "E2")],
                &[],
            ),
            make_entity("h2", "Employee", &[("name", "John")], &[]),
        ];
        let hgroups = Groups::new(&schema, homonyms.iter());
        assert_ne!(hgroups.roots[0], hgroups.roots[1]);
        assert_ne!(hgroups.roots[2], hgroups.roots[0]);
        assert_ne!(hgroups.roots[2], hgroups.roots[1]);
    }

    #[test]
    fn merge_parts_bridges_base_entities_regardless_of_part_order() {
        let schema = OntologySchema {
            entity_types: vec![EntityTypeDef {
                name: "Employee".into(),
                description: None,
                properties: BTreeMap::new(),
                keys: vec!["employee_id".into()],
                synonyms: vec![],
                iri: None,
                iri_source: None,
                same_as: vec![],
                subclass_of: None,
                disjoint_with: vec![],
                partition_key: Vec::new(),
                implied_name: false,
                related_synonyms: Vec::new(),
                broad_synonyms: Vec::new(),
                narrow_synonyms: Vec::new(),
                label: None,
            }],
            relation_types: vec![],
            constraints: vec![SchemaConstraint {
                kind: "unique".into(),
                target: "Employee.email".into(),
                params: Value::Null,
            }],
            saved_queries: Vec::new(),
        };
        let make_part = |entities: Vec<Entity>| OntologyIR {
            schema: schema.clone(),
            entities,
            relations: vec![],
            proposed_extensions: ProposedExtensions::default(),
            source: SourceMetadata::default(),
            passages: vec![],
            glossary: vec![],
            held: vec![],
            meta: serde_json::from_value(json!({
                "input_modality": "text",
                "schema_mode": "strict",
                "extraction_strategy": "schema_driven",
                "cache_hit": false,
                "provider": "offline",
                "model_used": "offline",
                "elapsed_ms": 0
            }))
            .unwrap(),
        };
        let part1 = make_part(vec![
            make_entity(
                "e0",
                "Employee",
                &[("name", "Alex Kim"), ("employee_id", "E100")],
                &[],
            ),
            make_entity(
                "e1",
                "Employee",
                &[("name", "A. Kim"), ("email", "alex@acme.com")],
                &[],
            ),
        ]);
        let part2 = make_part(vec![make_entity(
            "e2",
            "Employee",
            &[
                ("name", "Alex Kim"),
                ("employee_id", "E100"),
                ("email", "alex@acme.com"),
            ],
            &[],
        )]);

        let forward = merge_parts(vec![part1.clone(), part2.clone()]).unwrap();
        let reverse = merge_parts(vec![part2, part1]).unwrap();
        assert_eq!(forward.entities.len(), 1);
        assert_eq!(reverse.entities.len(), 1);
    }
}
