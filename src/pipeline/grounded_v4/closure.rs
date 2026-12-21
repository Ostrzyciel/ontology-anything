//! Deterministic canonicalization, coreference cue checks, and schema-driven
//! ontology graph closure for `grounded_v4`.

use std::collections::{HashMap, HashSet};

use crate::pipeline::grounded_v2::verify::{self, Unit};
use crate::schema::OntologySchema;

/// Strips unambiguous Korean honorific/anonymous suffixes (`씨`, `님`, `모씨`, `모`)
/// attached to a Hangul Person surface form, returning the shorter grounded prefix
/// and the number of trailing characters removed.
///
/// Never strips non-Person entities, non-Hangul names, or suffixes that would leave
/// an empty name.
pub fn canonicalize_person_name(ty: &str, surface: &str) -> (String, usize) {
    if !ty.eq_ignore_ascii_case("Person") {
        return (surface.to_string(), 0);
    }
    let trimmed = surface.trim();
    for suffix in ["모씨", "씨", "님", "모"] {
        if let Some(stem) = trimmed.strip_suffix(suffix) {
            let stem = stem.trim_end();
            // Only strip when the stem is non-empty and ends with a Hangul syllable
            // (so we never strip English or numeric tokens, and `박씨` -> `박`,
            // `김모` -> `김`, `장가휘님` -> `장가휘`).
            // The anonymizing `모`/`모씨` only follows a bare surname (`김모`, `남궁모씨`);
            // on a longer stem it is the given name's last syllable (`이정모`).
            if suffix.starts_with('모') && !is_bare_surname(stem) {
                continue;
            }
            if let Some(last) = stem.chars().last() {
                if is_hangul_syllable(last) {
                    let removed = trimmed.chars().count() - stem.chars().count();
                    return (stem.to_string(), removed);
                }
            }
        }
    }
    (surface.to_string(), 0)
}

/// One-syllable surnames, plus the common two-syllable compound surnames.
fn is_bare_surname(stem: &str) -> bool {
    const COMPOUND: [&str; 8] = [
        "남궁", "선우", "제갈", "황보", "독고", "사공", "서문", "동방",
    ];
    stem.chars().count() == 1 || COMPOUND.contains(&stem)
}

fn is_hangul_syllable(c: char) -> bool {
    ('\u{AC00}'..='\u{D7A3}').contains(&c)
}

/// True when `unit_text` contains a pronominal or anaphoric coreference cue
/// (e.g. `he`, `she`, `it`, `they`, `who`, `그`, `그녀`, `이들`, `해당`).
pub fn has_coref_cue(unit: &Unit) -> bool {
    const EN_CUES: [&str; 16] = [
        "he", "him", "his", "himself", "she", "her", "hers", "herself", "it", "its", "itself",
        "they", "them", "their", "who", "whose",
    ];
    let norm_str = unit.norm.as_string();
    for tok in norm_str.split_whitespace() {
        if EN_CUES.contains(&tok) {
            return true;
        }
    }
    // Korean anaphoric pronouns / demonstratives
    const KO_CUES: [&str; 6] = ["그는", "그가", "그의", "그녀", "이들은", "해당"];
    KO_CUES.iter().any(|c| unit.text.contains(c))
}

/// Checks whether an entity (by canonical name or any grounded alias) is mentioned in
/// any of the `scope` units.
pub fn entity_mentioned_in(
    units: &[Unit],
    scope: &[usize],
    name: &str,
    aliases: &[String],
) -> bool {
    if verify::match_name(units, scope, &[], name).is_some() {
        return true;
    }
    aliases
        .iter()
        .any(|a| verify::match_name(units, scope, &[], a).is_some())
}

const PRONOUN_STOPWORDS: [&str; 22] = [
    "he",
    "him",
    "his",
    "himself",
    "she",
    "her",
    "hers",
    "herself",
    "it",
    "its",
    "itself",
    "they",
    "them",
    "their",
    "theirs",
    "themselves",
    "who",
    "whom",
    "whose",
    "which",
    "that",
    "this",
];

const KO_PRONOUN_STOPWORDS: [&str; 12] = [
    "그",
    "그녀",
    "그들",
    "이들",
    "그는",
    "그가",
    "그의",
    "그녀는",
    "그녀가",
    "그녀의",
    "그들은",
    "해당",
];

/// True when an alias is a bare pronoun (`He`, `she`, `그녀`), which can never ground
/// an entity on its own: it matches almost any sentence regardless of who is meant.
pub fn is_pronoun_alias(s: &str) -> bool {
    let n = verify::normalize(s);
    PRONOUN_STOPWORDS.contains(&n.as_str()) || KO_PRONOUN_STOPWORDS.contains(&n.as_str())
}

/// Infers grounded aliases for an entity from model-provided aliases, leading-article
/// variants (`United States` <-> `the United States`), and repeated surnames for Person
/// entities. Every returned alias is verified to occur in `units`, and pronouns are excluded.
pub fn infer_grounded_aliases(
    ty: &str,
    name: &str,
    existing_aliases: &[String],
    units: &[Unit],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(verify::normalize(name));
    for a in existing_aliases {
        if is_pronoun_alias(a) {
            continue;
        }
        let na = verify::normalize(a);
        if !na.is_empty() && seen.insert(na) && verify::appears_anywhere(units, a) {
            out.push(a.clone());
        }
    }
    // Leading-article grounded alias (`United States` <-> `the United States`).
    let lower = name.to_ascii_lowercase();
    if let Some(stripped) = name
        .strip_prefix("The ")
        .or_else(|| name.strip_prefix("the "))
    {
        let ns = verify::normalize(stripped);
        if !ns.is_empty() && seen.insert(ns) && verify::appears_anywhere(units, stripped) {
            out.push(stripped.to_string());
        }
    } else if !lower.starts_with("the ") {
        let with_the = format!("the {name}");
        let nw = verify::normalize(&with_the);
        if seen.insert(nw) && verify::appears_anywhere(units, &with_the) {
            out.push(with_the);
        }
    }
    if ty.eq_ignore_ascii_case("Person") {
        let words: Vec<&str> = name.split_whitespace().collect();
        if words.len() >= 2 {
            let last = words
                .last()
                .copied()
                .unwrap_or("")
                .trim_matches(|c: char| !c.is_alphanumeric());
            // Only infer surname aliases of length >= 4 to avoid ambiguous short tokens.
            if last.chars().count() >= 4 {
                let nl = verify::normalize(last);
                if seen.insert(nl) && verify::mention_count(units, last) >= 2 {
                    out.push(last.to_string());
                }
            }
        }
    }
    out
}

/// Recovers an exact grounded source span when a multi-word entity name omits a middle
/// nickname/initial (e.g. `Wilfried Schneider` matching `Wilfried "Willi" Schneider` in
/// the cited unit). Returns a `verify::NameMatch` whose `surface` is the verbatim source
/// substring from first token through last token (bounded to <= 20 extra chars).
pub fn match_bridged_span(
    units: &[Unit],
    scope: &[usize],
    name: &str,
) -> Option<verify::NameMatch> {
    let norm = verify::normalize(name);
    let tokens: Vec<&str> = norm.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let first: Vec<char> = tokens[0].chars().collect();
    let last: Vec<char> = tokens[tokens.len() - 1].chars().collect();
    if first.len() < 3 || last.len() < 3 {
        return None;
    }
    let max_span_len = norm.chars().count() + 20;
    for &u in scope {
        let Some(unit) = units.get(u) else { continue };
        let hay = &unit.norm.chars;
        if let Some(s_pos) = verify::find_exact(hay, &first) {
            let after_first = s_pos + first.len();
            if after_first >= hay.len() {
                continue;
            }
            if let Some(rel_e) = verify::find_exact(&hay[after_first..], &last) {
                let e_pos = after_first + rel_e + last.len();
                if e_pos > s_pos && (e_pos - s_pos) <= max_span_len {
                    let cs = unit.norm.origin[s_pos] as usize;
                    let ce = unit.norm.origin[e_pos - 1] as usize + 1;
                    let surface: String = unit.text.chars().skip(cs).take(ce - cs).collect();
                    return Some(verify::NameMatch {
                        kind: verify::MatchKind::Fuzzy,
                        unit: u,
                        char_start: cs,
                        char_end: ce,
                        surface,
                    });
                }
            }
        }
    }
    None
}

/// A lightweight relation triple `(rel_type, src_idx, dst_idx)` for deterministic
/// ontology-level transitive and compositional closure.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClosureTriple {
    pub rel_ty: String,
    pub src: usize,
    pub dst: usize,
}

/// Computes deterministic schema-driven graph closure over verified relations:
/// 1. Transitive closure for self-typed containment/hierarchy relations (`T -> T`,
///    such as `WITHIN`, `PART_OF`, `SUBSIDIARY_OF`, `LOCATED_IN`).
/// 2. Compositional closure for location propagation: if `Org --LOCATED_IN--> L1`
///    and `L1 --WITHIN--> L2`, derives `Org --LOCATED_IN--> L2`.
///
/// Returns ONLY newly derived triples (not already in `existing`) together with
/// the sorted indices into `existing` of every grounded relation that entails them,
/// so each derived relation carries exactly the provenance of its own premise chain.
pub fn compute_closure(
    schema: &OntologySchema,
    existing: &[ClosureTriple],
) -> Vec<(ClosureTriple, Vec<usize>)> {
    let mut known: HashSet<ClosureTriple> = existing.iter().cloned().collect();
    let mut derived: Vec<(ClosureTriple, Vec<usize>)> = Vec::new();

    // Identify transitive self-typed relations from the schema.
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

    // Every triple in `all` keeps the indices of the `existing` relations it rests on.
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

    // 2. Compositional location propagation:
    //    If schema defines `LOCATED_IN(X -> L)` and `WITHIN(L -> L)`, then
    //    `LOCATED_IN(x, l1) ∧ WITHIN(l1, l2) => LOCATED_IN(x, l2)`.
    let has_loc_within_comp = schema
        .relation_types
        .iter()
        .any(|rt| rt.name == "LOCATED_IN")
        && schema
            .relation_types
            .iter()
            .any(|rt| rt.name == "WITHIN" && rt.source == rt.target);

    if has_loc_within_comp {
        let mut within_map: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
        for (idx, t) in all.iter().enumerate() {
            if t.rel_ty == "WITHIN" {
                within_map.entry(t.src).or_default().push((t.dst, idx));
            }
        }
        let mut comp_new = Vec::new();
        for (i1, t1) in all.iter().enumerate() {
            if t1.rel_ty != "LOCATED_IN" {
                continue;
            }
            if let Some(parents) = within_map.get(&t1.dst) {
                for &(l2, i2) in parents {
                    if l2 == t1.src || l2 == t1.dst {
                        continue;
                    }
                    let cand = ClosureTriple {
                        rel_ty: "LOCATED_IN".to_string(),
                        src: t1.src,
                        dst: l2,
                    };
                    if known.insert(cand.clone()) {
                        comp_new.push((cand, merge(&sources[i1], &sources[i2])));
                    }
                }
            }
        }
        derived.extend(comp_new);
    }

    derived
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{EntityTypeDef, RelationTypeDef};

    #[test]
    fn canonicalizes_korean_person_honorifics_safely() {
        assert_eq!(
            canonicalize_person_name("Person", "박씨"),
            ("박".to_string(), 1)
        );
        assert_eq!(
            canonicalize_person_name("Person", "김모"),
            ("김".to_string(), 1)
        );
        assert_eq!(
            canonicalize_person_name("Person", "김모씨"),
            ("김".to_string(), 2)
        );
        assert_eq!(
            canonicalize_person_name("Person", "장가휘님"),
            ("장가휘".to_string(), 1)
        );
        assert_eq!(
            canonicalize_person_name("Person", "김철수"),
            ("김철수".to_string(), 0)
        );
        // A given name ending in `모` is not the anonymizing suffix
        assert_eq!(
            canonicalize_person_name("Person", "이정모"),
            ("이정모".to_string(), 0)
        );
        assert_eq!(
            canonicalize_person_name("Person", "이정모씨"),
            ("이정모".to_string(), 1)
        );
        assert_eq!(
            canonicalize_person_name("Person", "남궁모씨"),
            ("남궁".to_string(), 2)
        );
        // Non-Person entities are untouched
        assert_eq!(
            canonicalize_person_name("Location", "수원시"),
            ("수원시".to_string(), 0)
        );
    }

    #[test]
    fn computes_transitive_and_compositional_closure() {
        let schema = OntologySchema {
            entity_types: vec![
                EntityTypeDef {
                    iri: None,
                    iri_source: None,
                    same_as: Vec::new(),
                    subclass_of: None,
                    name: "Organization".into(),
                    description: None,
                    properties: Default::default(),
                    keys: vec![],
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
                    description: None,
                    properties: Default::default(),
                    keys: vec![],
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
                    description: None,
                    source: "Location".into(),
                    target: "Location".into(),
                    properties: Default::default(),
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
                    name: "LOCATED_IN".into(),
                    description: None,
                    source: "Organization".into(),
                    target: "Location".into(),
                    properties: Default::default(),
                    cardinality: None,
                    key_columns: Vec::new(),
                    key_name: None,
                    label: None,
                    separator: None,
                },
            ],
            constraints: vec![],
            saved_queries: Vec::new(),
        };
        let existing = vec![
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
                rel_ty: "LOCATED_IN".into(),
                src: 0,
                dst: 1,
            },
        ];
        let derived = compute_closure(&schema, &existing);
        let triples: Vec<ClosureTriple> = derived.into_iter().map(|(t, _)| t).collect();
        assert!(triples.contains(&ClosureTriple {
            rel_ty: "WITHIN".into(),
            src: 1,
            dst: 3
        }));
        assert!(triples.contains(&ClosureTriple {
            rel_ty: "LOCATED_IN".into(),
            src: 0,
            dst: 2
        }));
        assert!(triples.contains(&ClosureTriple {
            rel_ty: "LOCATED_IN".into(),
            src: 0,
            dst: 3
        }));
    }
}
