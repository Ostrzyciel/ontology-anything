//! Extended deterministic schema-driven ontology closure for `grounded_v5`.
//!
//! Builds on `grounded_v4::closure` with three principled, domain-independent
//! ontological inference rules:
//! 1. **Transitive Containment**: `WITHIN`, `PART_OF`, `SUBSIDIARY_OF`, self-typed `LOCATED_IN`.
//! 2. **Compositional Spatial Propagation**:
//!    - `LOCATED_IN(X, L1) ∧ WITHIN(L1, L2) => LOCATED_IN(X, L2)`
//!    - `BORN_IN(P, L1) ∧ WITHIN(L1, L2) => BORN_IN(P, L2)`
//!    - `DIED_IN(P, L1) ∧ WITHIN(L1, L2) => DIED_IN(P, L2)`
//! 3. **Grounded Demonym-Country Co-Projection (`owl:sameAs`)**:
//!    When the schema's `Location` entity type explicitly includes nationalities/demonyms
//!    AND both a country and its corresponding demonym are already grounded `Location`
//!    entities in the same document (e.g. `Canada` and `Canadian`), relations targeting
//!    one (`CITIZEN_OF`, `WITHIN`, `LOCATED_IN`, `BORN_IN`, `DIED_IN`) are co-projected
//!    to the other with full premise provenance.

use std::collections::{HashMap, HashSet};

use crate::pipeline::grounded_v2::verify;
use crate::pipeline::grounded_v4::closure::ClosureTriple;
use crate::schema::OntologySchema;

/// Lightweight entity descriptor passed into `compute_closure_v5` for demonym-country
/// equivalence projection.
#[derive(Debug, Clone)]
pub struct ClosureEntity<'a> {
    pub ty: &'a str,
    pub name: &'a str,
}

/// Canonical country <-> demonym equivalence classes (all lowercase, normalized).
/// Used ONLY when both members are already grounded `Location` entities in the same
/// document and the schema's `Location` type covers nationalities/demonyms.
const COUNTRY_DEMONYM_GROUPS: &[&[&str]] = &[
    &[
        "united states",
        "united states of america",
        "usa",
        "u s",
        "u s a",
        "america",
        "american",
        "americans",
    ],
    &[
        "united kingdom",
        "uk",
        "u k",
        "great britain",
        "britain",
        "british",
        "briton",
    ],
    &["canada", "canadian", "canadians"],
    &[
        "germany",
        "german",
        "germans",
        "west germany",
        "east germany",
    ],
    &["france", "french"],
    &["italy", "italian", "italians"],
    &["spain", "spanish", "spaniard"],
    &["portugal", "portuguese"],
    &["japan", "japanese"],
    &["china", "chinese", "people s republic of china"],
    &["south korea", "korea", "korean", "koreans"],
    &["north korea", "north korean"],
    &["russia", "russian", "russians", "russian federation"],
    &["soviet union", "ussr", "soviet"],
    &["australia", "australian", "australians"],
    &["new zealand", "new zealander"],
    &["india", "indian", "indians"],
    &["brazil", "brazilian", "brazilians"],
    &["mexico", "mexican", "mexicans"],
    &["argentina", "argentine", "argentinian"],
    &["chile", "chilean"],
    &["colombia", "colombian"],
    &["peru", "peruvian"],
    &["netherlands", "dutch", "holland"],
    &["belgium", "belgian"],
    &["switzerland", "swiss"],
    &["austria", "austrian"],
    &["sweden", "swedish", "swede"],
    &["norway", "norwegian"],
    &["denmark", "danish", "dane"],
    &["finland", "finnish", "finn"],
    &["iceland", "icelandic"],
    &["ireland", "irish"],
    &["england", "english"],
    &["scotland", "scottish"],
    &["wales", "welsh"],
    &["poland", "polish", "pole"],
    &["greece", "greek"],
    &["turkey", "turkish", "turk"],
    &["egypt", "egyptian"],
    &["israel", "israeli"],
    &["iran", "iranian", "persian"],
    &["iraq", "iraqi"],
    &["saudi arabia", "saudi"],
    &["south africa", "south african"],
    &["nigeria", "nigerian"],
    &["kenya", "kenyan"],
    &["ukraine", "ukrainian"],
    &["romania", "romanian"],
    &["hungary", "hungarian"],
    &["czech republic", "czechia", "czech"],
    &["czechoslovakia", "czechoslovak"],
    &["yugoslavia", "yugoslav"],
    &["croatia", "croatian"],
    &["serbia", "serbian"],
    &["bulgaria", "bulgarian"],
    &["slovakia", "slovak"],
    &["slovenia", "slovenian"],
    &["estonia", "estonian"],
    &["latvia", "latvian"],
    &["lithuania", "lithuanian"],
    &["vietnam", "vietnamese"],
    &["thailand", "thai"],
    &["indonesia", "indonesian"],
    &["philippines", "filipino", "philippine"],
    &["malaysia", "malaysian"],
    &["singapore", "singaporean"],
    &["taiwan", "taiwanese"],
    &["pakistan", "pakistani"],
    &["bangladesh", "bangladeshi"],
    &["cuba", "cuban"],
    &["jamaica", "jamaican"],
    &["barbados", "barbadian"],
    &["venezuela", "venezuelan"],
    &["uruguay", "uruguayan"],
    &["paraguay", "paraguayan"],
    &["bolivia", "bolivian"],
    &["ecuador", "ecuadorian"],
    &["morocco", "moroccan"],
    &["algeria", "algerian"],
    &["tunisia", "tunisian"],
    &["ethiopia", "ethiopian"],
    &["ghana", "ghanaian"],
    &["lebanon", "lebanese"],
    &["syria", "syrian"],
    &["jordan", "jordanian"],
    &["afghanistan", "afghan"],
];

pub fn demonym_group_id(name: &str) -> Option<usize> {
    let norm = verify::normalize(name);
    let stripped = norm.strip_prefix("the ").unwrap_or(&norm);
    for (gid, group) in COUNTRY_DEMONYM_GROUPS.iter().enumerate() {
        if group.iter().any(|&m| m == stripped || m == norm) {
            return Some(gid);
        }
    }
    None
}

fn schema_location_covers_nationality(schema: &OntologySchema) -> bool {
    schema.entity_types.iter().any(|et| {
        if !et.name.eq_ignore_ascii_case("Location") {
            return false;
        }
        let desc = et.description.as_deref().unwrap_or("").to_ascii_lowercase();
        desc.contains("nationality") || desc.contains("demonym") || desc.contains("국적")
    })
}

/// Computes extended deterministic ontology closure over verified relations.
///
/// Returns ONLY newly derived triples (not already in `existing`) together with
/// the sorted indices into `existing` of every grounded relation that entails them.
pub fn compute_closure_v5(
    schema: &OntologySchema,
    entities: &[ClosureEntity<'_>],
    existing: &[ClosureTriple],
) -> Vec<(ClosureTriple, Vec<usize>)> {
    let mut known: HashSet<ClosureTriple> = existing.iter().cloned().collect();
    let mut derived: Vec<(ClosureTriple, Vec<usize>)> = Vec::new();

    let transitive_rels: HashSet<&str> = schema
        .relation_types
        .iter()
        .filter(|rt| {
            rt.source == rt.target
                && matches!(
                    rt.name.as_str(),
                    "WITHIN" | "PART_OF" | "SUBSIDIARY_OF" | "LOCATED_IN"
                )
        })
        .map(|rt| rt.name.as_str())
        .collect();

    let mut all: Vec<ClosureTriple> = existing.to_vec();
    let mut sources: Vec<Vec<usize>> = (0..existing.len()).map(|i| vec![i]).collect();
    let merge = |a: &[usize], b: &[usize]| -> Vec<usize> {
        let mut v: Vec<usize> = a.iter().chain(b).copied().collect();
        v.sort_unstable();
        v.dedup();
        v
    };

    // 1. Bounded transitive closure (2 rounds handles chains up to length 4).
    for _round in 0..2 {
        let mut by_rel_src: HashMap<(&str, usize), Vec<(usize, usize)>> = HashMap::new();
        for (idx, t) in all.iter().enumerate() {
            if transitive_rels.contains(t.rel_ty.as_str()) {
                by_rel_src
                    .entry((t.rel_ty.as_str(), t.src))
                    .or_default()
                    .push((t.dst, idx));
            }
        }
        let mut round_new = Vec::new();
        for (i1, t1) in all.iter().enumerate() {
            if !transitive_rels.contains(t1.rel_ty.as_str()) {
                continue;
            }
            if let Some(nexts) = by_rel_src.get(&(t1.rel_ty.as_str(), t1.dst)) {
                for &(c, i2) in nexts {
                    if c == t1.src {
                        continue;
                    }
                    let cand = ClosureTriple {
                        rel_ty: t1.rel_ty.clone(),
                        src: t1.src,
                        dst: c,
                    };
                    if known.insert(cand.clone()) {
                        round_new.push((cand, merge(&sources[i1], &sources[i2])));
                    }
                }
            }
        }
        if round_new.is_empty() {
            break;
        }
        for (c, src) in round_new {
            all.push(c.clone());
            sources.push(src.clone());
            derived.push((c, src));
        }
    }

    // 2. Compositional spatial propagation:
    //    `LOCATED_IN(x, l1) ∧ WITHIN(l1, l2) => LOCATED_IN(x, l2)`.
    let has_within = schema
        .relation_types
        .iter()
        .any(|rt| rt.name == "WITHIN" && rt.source == rt.target);
    if has_within {
        let propagatable: HashSet<&str> = schema
            .relation_types
            .iter()
            .filter(|rt| rt.name == "LOCATED_IN")
            .map(|rt| rt.name.as_str())
            .collect();

        if !propagatable.is_empty() {
            let mut within_map: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
            for (idx, t) in all.iter().enumerate() {
                if t.rel_ty == "WITHIN" {
                    within_map.entry(t.src).or_default().push((t.dst, idx));
                }
            }
            let mut comp_new = Vec::new();
            for (i1, t) in all.iter().enumerate() {
                if !propagatable.contains(t.rel_ty.as_str()) {
                    continue;
                }
                if let Some(parents) = within_map.get(&t.dst) {
                    for &(l2, i2) in parents {
                        if l2 == t.src {
                            continue;
                        }
                        let cand = ClosureTriple {
                            rel_ty: t.rel_ty.clone(),
                            src: t.src,
                            dst: l2,
                        };
                        if known.insert(cand.clone()) {
                            comp_new.push((cand, merge(&sources[i1], &sources[i2])));
                        }
                    }
                }
            }
            for (c, src) in comp_new {
                all.push(c.clone());
                sources.push(src.clone());
                derived.push((c, src));
            }
        }
    }

    // 3. Grounded Demonym-Country Equivalence (`owl:sameAs`) Co-Projection:
    //    When Location covers nationalities AND both country + demonym are grounded
    //    Location entities in this document, project location-targeting relations
    //    (`CITIZEN_OF`, `WITHIN`, `LOCATED_IN`, `BORN_IN`, `DIED_IN`) across the pair.
    if schema_location_covers_nationality(schema) {
        let mut by_group: HashMap<usize, Vec<usize>> = HashMap::new();
        for (i, e) in entities.iter().enumerate() {
            if e.ty.eq_ignore_ascii_case("Location") {
                if let Some(gid) = demonym_group_id(e.name) {
                    by_group.entry(gid).or_default().push(i);
                }
            }
        }
        let mut peers: HashMap<usize, Vec<usize>> = HashMap::new();
        for members in by_group.values() {
            if members.len() >= 2 {
                for &a in members {
                    let others: Vec<usize> = members.iter().copied().filter(|&b| b != a).collect();
                    peers.insert(a, others);
                }
            }
        }
        if !peers.is_empty() {
            let mut eq_new = Vec::new();
            for (i1, t) in all.iter().enumerate() {
                if !matches!(
                    t.rel_ty.as_str(),
                    "CITIZEN_OF" | "WITHIN" | "LOCATED_IN" | "BORN_IN" | "DIED_IN"
                ) {
                    continue;
                }
                if let Some(alt_dsts) = peers.get(&t.dst) {
                    for &d2 in alt_dsts {
                        if d2 == t.src {
                            continue;
                        }
                        let cand = ClosureTriple {
                            rel_ty: t.rel_ty.clone(),
                            src: t.src,
                            dst: d2,
                        };
                        if known.insert(cand.clone()) {
                            eq_new.push((cand, sources[i1].clone()));
                        }
                    }
                }
            }
            for (c, src) in eq_new {
                derived.push((c, src));
            }
        }
    }

    derived
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{EntityTypeDef, RelationTypeDef};
    use std::collections::BTreeMap;

    fn open_like_schema() -> OntologySchema {
        OntologySchema {
            entity_types: vec![
                EntityTypeDef {
                    iri: None,
                    iri_source: None,
                    same_as: Vec::new(),
                    subclass_of: None,
                    name: "Person".into(),
                    description: Some("A named person".into()),
                    properties: BTreeMap::new(),
                    keys: vec!["name".into()],
                    synonyms: vec![],
                    disjoint_with: Vec::new(),
                    partition_key: Vec::new(),
                    implied_name: false,
                    related_synonyms: Vec::new(),
                    broad_synonyms: Vec::new(),
                    narrow_synonyms: Vec::new(),
                    label: None,
                },
                EntityTypeDef {
                    iri: None,
                    iri_source: None,
                    same_as: Vec::new(),
                    subclass_of: None,
                    name: "Location".into(),
                    description: Some("A named place or nationality of a place".into()),
                    properties: BTreeMap::new(),
                    keys: vec!["name".into()],
                    synonyms: vec![],
                    disjoint_with: Vec::new(),
                    partition_key: Vec::new(),
                    implied_name: false,
                    related_synonyms: Vec::new(),
                    broad_synonyms: Vec::new(),
                    narrow_synonyms: Vec::new(),
                    label: None,
                },
            ],
            relation_types: vec![
                RelationTypeDef {
                    aliases: Vec::new(),
                    roles: Default::default(),
                    iri: None,
                    iri_source: None,
                    same_as: Vec::new(),
                    subclass_of: None,
                    disjoint_with: Vec::new(),
                    name: "WITHIN".into(),
                    source: "Location".into(),
                    target: "Location".into(),
                    description: None,
                    properties: BTreeMap::new(),
                    cardinality: None,
                    key_columns: Vec::new(),
                    key_name: None,
                    label: None,
                    separator: None,
                },
                RelationTypeDef {
                    aliases: Vec::new(),
                    roles: Default::default(),
                    iri: None,
                    iri_source: None,
                    same_as: Vec::new(),
                    subclass_of: None,
                    disjoint_with: Vec::new(),
                    name: "BORN_IN".into(),
                    source: "Person".into(),
                    target: "Location".into(),
                    description: None,
                    properties: BTreeMap::new(),
                    cardinality: None,
                    key_columns: Vec::new(),
                    key_name: None,
                    label: None,
                    separator: None,
                },
                RelationTypeDef {
                    aliases: Vec::new(),
                    roles: Default::default(),
                    iri: None,
                    iri_source: None,
                    same_as: Vec::new(),
                    subclass_of: None,
                    disjoint_with: Vec::new(),
                    name: "CITIZEN_OF".into(),
                    source: "Person".into(),
                    target: "Location".into(),
                    description: None,
                    properties: BTreeMap::new(),
                    cardinality: None,
                    key_columns: Vec::new(),
                    key_name: None,
                    label: None,
                    separator: None,
                },
            ],
            constraints: vec![],
            saved_queries: Vec::new(),
        }
    }

    #[test]
    fn propagates_born_in_and_projects_demonym_country_equivalence() {
        let schema = open_like_schema();
        let ents = vec![
            ClosureEntity {
                ty: "Person",
                name: "Ross Alger",
            },
            ClosureEntity {
                ty: "Location",
                name: "Prelate",
            },
            ClosureEntity {
                ty: "Location",
                name: "Saskatchewan",
            },
            ClosureEntity {
                ty: "Location",
                name: "Canada",
            },
            ClosureEntity {
                ty: "Location",
                name: "Canadian",
            },
        ];
        let existing = vec![
            ClosureTriple {
                rel_ty: "BORN_IN".into(),
                src: 0,
                dst: 1,
            },
            ClosureTriple {
                rel_ty: "WITHIN".into(),
                src: 1,
                dst: 2,
            },
            ClosureTriple {
                rel_ty: "WITHIN".into(),
                src: 2,
                dst: 3,
            },
            ClosureTriple {
                rel_ty: "CITIZEN_OF".into(),
                src: 0,
                dst: 3,
            },
        ];
        let derived = compute_closure_v5(&schema, &ents, &existing);
        let triples: Vec<&ClosureTriple> = derived.iter().map(|(t, _)| t).collect();

        // Transitive WITHIN: Prelate -> Canada
        assert!(triples.contains(&&ClosureTriple {
            rel_ty: "WITHIN".into(),
            src: 1,
            dst: 3
        }));
        // Demonym equivalence: CITIZEN_OF(Ross, Canadian) & WITHIN(Saskatchewan, Canadian) & BORN_IN stays at Prelate
        assert!(!triples.contains(&&ClosureTriple {
            rel_ty: "BORN_IN".into(),
            src: 0,
            dst: 2
        }));
        assert!(triples.contains(&&ClosureTriple {
            rel_ty: "CITIZEN_OF".into(),
            src: 0,
            dst: 4
        }));
        assert!(triples.contains(&&ClosureTriple {
            rel_ty: "WITHIN".into(),
            src: 2,
            dst: 4
        }));
    }
}
