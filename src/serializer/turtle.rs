//! RDF 1.1 Turtle, the same graph as JSON-LD in the text form triple stores load.
//!
//! * Entities are `ent:<stable id>` ([`crate::ir::stable_id_map`]) with `a <Type>`,
//!   `rdfs:label`, one triple per property value, `oa:alias`, `oa:confidence`, every
//!   distinct quote the verifier did not reject as `oa:evidence` and every distinct
//!   source location as `oa:locator` (`page 3`, `page 9`).
//! * Each current relation is a direct triple on its source, plus an `rdf:Statement` with
//!   its locators, evidence, confidence and properties when it has any.
//! * A superseded or retracted relation (`status`) is never a direct triple: RDF reads a
//!   triple asserted on its own as current, and a status on an `rdf:Statement` about it
//!   does not take it back. It goes out only as an `rdf:Statement` (`rdf:subject`,
//!   `rdf:predicate`, `rdf:object`) with `oa:factStatus`, `oa:retractedReason`, its
//!   provenance and lineage, so no RDF reader takes it for a current fact. Meta Ontology
//!   Lean's `meta-ontology oa-loss` (MOL-122, meta-ontology-lean bb1b0c3f) found the old
//!   output asserting a corrected `Cleo WORKS_FOR Acme` as current. A retracted entity
//!   keeps its node with `oa:factStatus`, which readers take as retired with its facts.
//! * Entities and statements carry their lineage: `oa:source_blake3`, `oa:strategy`,
//!   `oa:model` and `oa:accepted_by`.
//! * The run is an `oa:ExtractionRun` node whose properties are `meta`
//!   (`oa:extraction_strategy "grounded_v17"`).
//! * The schema's value rules are SHACL shapes on the run's own vocabulary
//!   ([`crate::schema::shacl::property_shapes`]): one `oa:<Type>Shape` per entity type
//!   with `sh:minCount`, `sh:maxCount`, `sh:in`, range facets and `sh:pattern`, so a SHACL
//!   validator (pySHACL, TopBraid) checks the facts, and `--schema` reads them back.

use serde_json::Value;
use std::collections::HashMap;
use std::fmt::Write;

use super::json_ld::{xsd_range, Ns};
use super::stream::TextOut;
use super::{fact_evidences, fact_locators, meta_pairs};
use crate::ir::{stable_id_map, stable_relation_id, FactLineage, OntologyIR};
use crate::schema::turtle::{OBO_IN_OWL, SKOS};
use crate::schema::ConstraintKind;

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const OWL: &str = "http://www.w3.org/2002/07/owl#";
const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
const SH: &str = "http://www.w3.org/ns/shacl#";

/// A string literal with Turtle escapes.
pub(crate) fn literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `<iri>` with the characters Turtle forbids in IRIs percent-encoded.
fn iri(full: &str) -> String {
    let mut out = String::with_capacity(full.len() + 2);
    out.push('<');
    for c in full.chars() {
        if (c as u32) <= 0x20 || matches!(c, '<' | '>' | '"' | '{' | '}' | '|' | '^' | '`' | '\\') {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                let _ = write!(out, "%{b:02X}");
            }
        } else {
            out.push(c);
        }
    }
    out.push('>');
    out
}

/// Percent-encodes everything but unreserved ASCII, for a name inside a namespace.
pub(crate) fn local(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn safe_pname(name: &str) -> bool {
    let mut cs = name.chars();
    cs.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `prefix:name` when `name` is a plain identifier, else the full IRI.
fn term(prefix: &str, ns: &str, name: &str) -> String {
    if safe_pname(name) {
        format!("{prefix}:{name}")
    } else {
        iri(&format!("{ns}{}", local(name)))
    }
}

fn relation_term(namespace: &str, name: &str) -> String {
    let local = super::relation_local(name);
    if local.starts_with(crate::schema::turtle::AUX_INVERSE_PREFIX) {
        iri(&format!("{namespace}{local}"))
    } else {
        term("oa", namespace, &local)
    }
}

/// Objects for one JSON value: arrays repeat the predicate, objects become `rdf:JSON`.
fn objects(v: &Value, xsd_hint: Option<&str>) -> Vec<String> {
    match v {
        Value::Null => Vec::new(),
        Value::Bool(b) => vec![b.to_string()],
        Value::Number(n) => {
            let dt = if n.is_i64() || n.is_u64() {
                "xsd:integer"
            } else {
                "xsd:double"
            };
            vec![format!("{}^^{dt}", literal(&n.to_string()))]
        }
        Value::String(s) => match xsd_hint {
            Some(dt @ ("xsd:date" | "xsd:dateTime")) => {
                vec![format!("{}^^{dt}", literal(s))]
            }
            _ => vec![literal(s)],
        },
        Value::Array(a) => a.iter().flat_map(|x| objects(x, xsd_hint)).collect(),
        Value::Object(_) => vec![format!("{}^^rdf:JSON", literal(&v.to_string()))],
    }
}

/// `oa:source_blake3`, `oa:strategy`, `oa:model` and `oa:accepted_by` of one fact.
fn lineage_pos(l: Option<&FactLineage>) -> Vec<(String, Vec<String>)> {
    let Some(l) = l else { return Vec::new() };
    vec![
        ("oa:source_blake3".into(), vec![literal(&l.source_blake3)]),
        ("oa:strategy".into(), vec![literal(&l.strategy)]),
        (
            "oa:model".into(),
            l.models.iter().map(|m| literal(m)).collect(),
        ),
        ("oa:accepted_by".into(), vec![literal(&l.accepted_by)]),
    ]
}

/// `oa:evidence` and `oa:locator` with every distinct quote and source location.
fn provenance_pos(prov: &[crate::ir::Provenance]) -> [(String, Vec<String>); 2] {
    [
        (
            "oa:evidence".into(),
            fact_evidences(prov).into_iter().map(literal).collect(),
        ),
        (
            "oa:locator".into(),
            fact_locators(prov).iter().map(|l| literal(l)).collect(),
        ),
    ]
}

/// `oa:factStatus` (`superseded` / `retracted`) and `oa:retractedReason` of a fact the
/// source corrected or withdrew.
fn status_pos(
    status: Option<crate::ir::FactStatus>,
    reason: Option<&str>,
) -> Vec<(String, Vec<String>)> {
    let Some(st) = status else {
        return Vec::new();
    };
    vec![
        ("oa:factStatus".into(), vec![literal(st.as_str())]),
        (
            "oa:retractedReason".into(),
            reason.map(literal).into_iter().collect(),
        ),
    ]
}

/// What else a type goes by, in the predicates Meta Ontology Lean and OBO tools read: the
/// label text its name was made from as `skos:prefLabel`, then each oboInOwl synonym
/// predicate of [`crate::schema::EntityTypeDef::synonym_predicates`]. Exact synonyms are names; related
/// ones (`oboInOwl:hasRelatedSynonym`, with any `skos:altLabel` read in) are weaker synonym
/// evidence for Meta Ontology Lean (MOL-99) and never a name predicate; broad and narrow
/// ones go out as `oboInOwl:hasBroadSynonym` / `oboInOwl:hasNarrowSynonym`, which Meta
/// Ontology Lean does not read, so they never turn into a synonym match.
fn name_pos(
    name: &str,
    label: Option<&str>,
    synonyms: &[(&str, &[String])],
) -> Vec<(String, Vec<String>)> {
    let mut pos = vec![(
        "skos:prefLabel".into(),
        label
            .filter(|l| *l != name)
            .map(literal)
            .into_iter()
            .collect(),
    )];
    pos.extend(synonyms.iter().map(|(p, v)| {
        (
            format!("oboInOwl:{p}"),
            v.iter().map(|x| literal(x)).collect::<Vec<_>>(),
        )
    }));
    pos
}

/// Writes one subject block: `subject p1 o1 , o2 ;\n    p2 o3 .`
fn block(out: &mut String, subject: &str, pos: &[(String, Vec<String>)]) {
    let pos: Vec<&(String, Vec<String>)> = pos.iter().filter(|(_, o)| !o.is_empty()).collect();
    if pos.is_empty() {
        return;
    }
    out.push_str(subject);
    for (i, (p, objs)) in pos.iter().enumerate() {
        out.push_str(if i == 0 { " " } else { " ;\n    " });
        out.push_str(p);
        out.push(' ');
        out.push_str(&objs.join(" , "));
    }
    out.push_str(" .\n");
}

pub fn serialize(ir: &OntologyIR, base_iri: &str) -> String {
    let mut bytes = Vec::new();
    let mut out = TextOut::new(&mut bytes, false);
    // Writing into a `Vec` cannot fail.
    let _ = write(ir.clone(), base_iri, &mut out).and_then(|_| out.finish());
    String::from_utf8(bytes).unwrap_or_default()
}

/// Writes the Turtle document into `out` while consuming `ir`: each subject block is
/// written and its fact dropped before the next.
pub(crate) fn write(
    mut ir: OntologyIR,
    base_iri: &str,
    out: &mut TextOut<'_>,
) -> std::io::Result<()> {
    let ns = Ns::new(base_iri);
    out.push_str("# ontology-anything Turtle export\n");
    for (p, i) in [
        ("rdf", RDF),
        ("rdfs", RDFS),
        ("owl", OWL),
        ("xsd", XSD),
        ("sh", SH),
        ("skos", SKOS),
        ("oboInOwl", OBO_IN_OWL),
        ("oa", ns.vocab.as_str()),
        ("ent", ns.entity.as_str()),
        ("rel", ns.relation.as_str()),
    ] {
        let _ = writeln!(out, "@prefix {p}: {} .", iri(i));
    }
    out.push('\n');

    // The run.
    let mut run: Vec<(String, Vec<String>)> = vec![("a".into(), vec!["oa:ExtractionRun".into()])];
    for (k, v) in meta_pairs(&ir) {
        run.push((term("oa", &ns.vocab, &k), objects(&v, None)));
    }
    block(out, "[]", &run);
    out.push('\n');

    let class = |name: &str| -> String {
        match ir
            .schema
            .entity_types
            .iter()
            .find(|e| e.name == name)
            .and_then(|e| e.iri.as_deref())
        {
            Some(i) => iri(i),
            None => term("oa", &ns.vocab, name),
        }
    };
    let verb = |rel: &str| -> String {
        match ir
            .schema
            .relation_types
            .iter()
            .find(|r| r.name == rel)
            .and_then(|r| r.iri.as_deref())
        {
            Some(i) => iri(i),
            None => relation_term(&ns.vocab, rel),
        }
    };
    let ranges: HashMap<&str, &'static str> = ir
        .schema
        .entity_types
        .iter()
        .flat_map(|e| e.properties.iter())
        .map(|(k, d)| (k.as_str(), xsd_range(&d.prop_type)))
        .collect();

    let ids = stable_id_map(&ir);
    let node = |id: &str| -> String {
        let s = ids.get(id).map(String::as_str).unwrap_or(id);
        term("ent", &ns.entity, s)
    };
    let relations = std::mem::take(&mut ir.relations);
    // Only current relations are asserted as direct triples; a superseded or retracted one
    // lives in its `rdf:Statement` alone (see the module docs).
    let mut outgoing: HashMap<&str, Vec<&crate::ir::Relation>> = HashMap::new();
    let mut statement_only = 0usize;
    for r in &relations {
        if r.status.is_some() {
            statement_only += 1;
            continue;
        }
        outgoing.entry(r.source_id.as_str()).or_default().push(r);
    }
    tracing::debug!(
        format = "turtle",
        statement_only,
        "superseded or retracted relations written as rdf:Statement only"
    );

    // (locators, evidence quotes) written, for the log.
    let mut written = (0usize, 0usize);
    for e in std::mem::take(&mut ir.entities) {
        let mut pos: Vec<(String, Vec<String>)> = vec![("a".into(), vec![class(&e.entity_type)])];
        if let Some(n) = e.display_name() {
            pos.push(("rdfs:label".into(), vec![literal(&n)]));
        }
        for (k, v) in &e.properties {
            let hint = ranges.get(k.as_str()).copied();
            pos.push((term("oa", &ns.vocab, k), objects(v, hint)));
        }
        pos.push((
            "oa:alias".into(),
            e.aliases.iter().map(|a| literal(a)).collect(),
        ));
        if let Some(c) = e.confidence {
            pos.push((
                "oa:confidence".into(),
                vec![format!("{}^^xsd:decimal", literal(&format!("{c}")))],
            ));
        }
        let prov = provenance_pos(&e.provenance);
        written.0 += prov[1].1.len();
        written.1 += prov[0].1.len();
        pos.extend(prov);
        pos.extend(lineage_pos(e.lineage.as_deref()));
        pos.extend(status_pos(e.status, e.retracted_reason.as_deref()));
        if let Some(rels) = outgoing.get(e.id.as_str()) {
            let mut by_verb: Vec<(String, Vec<String>)> = Vec::new();
            for r in rels {
                let v = verb(&r.relation_type);
                let o = node(&r.target_id);
                match by_verb.iter_mut().find(|(x, _)| *x == v) {
                    Some((_, objs)) => {
                        if !objs.contains(&o) {
                            objs.push(o)
                        }
                    }
                    None => by_verb.push((v, vec![o])),
                }
            }
            pos.extend(by_verb);
        }
        block(out, &node(&e.id), &pos);
        out.spill()?;
    }
    drop(outgoing);

    // Statements keep each relation's locators, evidence and properties.
    let mut statements = 0usize;
    for r in relations {
        if r.provenance.is_empty()
            && r.confidence.is_none()
            && r.properties.is_empty()
            && r.lineage.is_none()
            && r.status.is_none()
        {
            continue;
        }
        statements += 1;
        let mut pos: Vec<(String, Vec<String>)> = vec![
            ("a".into(), vec!["rdf:Statement".into()]),
            ("rdf:subject".into(), vec![node(&r.source_id)]),
            ("rdf:predicate".into(), vec![verb(&r.relation_type)]),
            ("rdf:object".into(), vec![node(&r.target_id)]),
        ];
        for (k, v) in &r.properties {
            pos.push((term("oa", &ns.vocab, k), objects(v, None)));
        }
        if let Some(c) = r.confidence {
            pos.push((
                "oa:confidence".into(),
                vec![format!("{}^^xsd:decimal", literal(&format!("{c}")))],
            ));
        }
        let prov = provenance_pos(&r.provenance);
        written.0 += prov[1].1.len();
        written.1 += prov[0].1.len();
        pos.extend(prov);
        pos.extend(lineage_pos(r.lineage.as_deref()));
        pos.extend(status_pos(r.status, r.retracted_reason.as_deref()));
        let stable = |id: &str| ids.get(id).cloned().unwrap_or_else(|| id.to_string());
        let rid = stable_relation_id(
            &r.relation_type,
            &stable(&r.source_id),
            &stable(&r.target_id),
        );
        block(out, &term("rel", &ns.relation, &rid), &pos);
        out.spill()?;
    }
    tracing::debug!(
        format = "turtle",
        statements,
        locators = written.0,
        evidence = written.1,
        "provenance written"
    );

    // The schema as RDFS / OWL declarations under this run's own vocabulary (`oa:`).
    // Public IRIs (`iri`, `same_as`) are linked via `owl:equivalentClass` /
    // `owl:equivalentProperty` only and never receive schema rules directly.
    let own_class = |name: &str| term("oa", &ns.vocab, name);
    let own_class_iri = |name: &str| format!("{}{name}", ns.vocab);
    let own_verb = |rel: &str| relation_term(&ns.vocab, rel);
    let own_verb_iri = |rel: &str| format!("{}{}", ns.vocab, super::relation_local(rel));
    let own_prop = |prop: &str| term("oa", &ns.vocab, prop);

    if !ir.schema.entity_types.is_empty() || !ir.schema.relation_types.is_empty() {
        out.push('\n');
    }

    let self_rules = super::self_restrictions(&ir.schema);
    for et in &ir.schema.entity_types {
        let mut pos: Vec<(String, Vec<String>)> = vec![
            ("a".into(), vec!["rdfs:Class".into(), "owl:Class".into()]),
            ("rdfs:label".into(), vec![literal(&et.name)]),
        ];
        pos.extend(name_pos(
            &et.name,
            et.label.as_deref(),
            &et.synonym_predicates(),
        ));
        if let Some(d) = &et.description {
            pos.push(("rdfs:comment".into(), vec![literal(d)]));
        }
        let parent_position = pos.len();
        let mut parents: Vec<_> = et.subclass_of.iter().map(|p| own_class(p)).collect();
        if !et.disjoint_with.is_empty() {
            pos.push((
                "owl:disjointWith".into(),
                et.disjoint_with.iter().map(|d| own_class(d)).collect(),
            ));
        }
        let has_custom_keys = !et.keys.is_empty() && !(et.keys.len() == 1 && et.keys[0] == "name");
        if has_custom_keys {
            let key_list: Vec<String> = et.keys.iter().map(|k| own_prop(k)).collect();
            pos.push((
                "owl:hasKey".into(),
                vec![format!("( {} )", key_list.join(" "))],
            ));
        }
        let mut eq: Vec<String> = Vec::new();
        let own_iri = own_class_iri(&et.name);
        if let Some(i) = et.iri.as_ref().filter(|i| **i != own_iri) {
            eq.push(iri(i));
        }
        eq.extend(et.same_as.iter().map(|s| iri(s)));
        let subject = own_class(&et.name);
        let mut reverse = Vec::new();
        if let Some(rules) = self_rules.get(et.name.as_str()) {
            for (relation, directions) in rules {
                let restriction = format!(
                    "[ a owl:Restriction ; owl:onProperty {} ; owl:hasSelf true ]",
                    own_verb(relation)
                );
                if directions.forward && directions.reverse {
                    eq.push(restriction);
                } else if directions.forward {
                    parents.push(restriction);
                } else {
                    reverse.push(restriction);
                }
            }
        }
        // Keep the original declaration order for classes without self restrictions.
        if !parents.is_empty() {
            pos.insert(parent_position, ("rdfs:subClassOf".into(), parents));
        }
        if !eq.is_empty() {
            pos.push(("owl:equivalentClass".into(), eq));
        }
        block(out, &subject, &pos);
        for restriction in reverse {
            block(
                out,
                &restriction,
                &[("rdfs:subClassOf".into(), vec![subject.clone()])],
            );
        }
    }

    // One declaration per datatype property name. Multiple domains use `owl:unionOf`,
    // and ranges emit `rdfs:Datatype` + `owl:oneOf` when all domains share the same enum
    // or a single `xsd:` range when all domains agree on the type.
    struct DatatypePropDecl<'a> {
        name: &'a String,
        domains: Vec<String>,
        ranges: Vec<&'static str>,
        enums: Vec<Option<&'a Vec<String>>>,
        aliases: Vec<&'a String>,
    }
    let mut props: Vec<DatatypePropDecl<'_>> = Vec::new();
    for et in &ir.schema.entity_types {
        for (pn, pd) in &et.properties {
            let range = xsd_range(&pd.prop_type);
            let ev = pd.enum_values.as_ref().filter(|v| !v.is_empty());
            match props.iter_mut().find(|p| p.name == pn) {
                Some(prop) => {
                    prop.domains.push(own_class(&et.name));
                    if !prop.ranges.contains(&range) {
                        prop.ranges.push(range);
                    }
                    prop.enums.push(ev);
                    for a in &pd.aliases {
                        if !prop.aliases.contains(&a) {
                            prop.aliases.push(a);
                        }
                    }
                }
                None => props.push(DatatypePropDecl {
                    name: pn,
                    domains: vec![own_class(&et.name)],
                    ranges: vec![range],
                    enums: vec![ev],
                    aliases: pd.aliases.iter().collect(),
                }),
            }
        }
    }
    for DatatypePropDecl {
        name: pn,
        domains: doms,
        ranges: prop_ranges,
        enums,
        aliases,
    } in props
    {
        let mut pos: Vec<(String, Vec<String>)> = vec![
            (
                "a".into(),
                vec!["rdf:Property".into(), "owl:DatatypeProperty".into()],
            ),
            ("rdfs:label".into(), vec![literal(pn)]),
        ];
        // Other names of the property (table headers, JSON keys) for a lossless reread.
        if !aliases.is_empty() {
            pos.push((
                "skos:altLabel".into(),
                aliases.iter().map(|a| literal(a)).collect(),
            ));
        }
        if let [one] = doms.as_slice() {
            pos.push(("rdfs:domain".into(), vec![one.clone()]));
        } else {
            pos.push((
                "rdfs:domain".into(),
                vec![format!(
                    "[ a owl:Class ; owl:unionOf ( {} ) ]",
                    doms.join(" ")
                )],
            ));
        }
        let common_enum: Option<&Vec<String>> = match enums.as_slice() {
            [Some(first), rest @ ..] if rest.iter().all(|e| *e == Some(*first)) => Some(*first),
            _ => None,
        };
        if let Some(vals) = common_enum {
            let typed = match prop_ranges.as_slice() {
                [one] if *one != "xsd:string" => Some(*one),
                _ => None,
            };
            let list: Vec<String> = vals
                .iter()
                .map(|v| match typed {
                    Some(dt) => format!("{}^^{dt}", literal(v)),
                    None => literal(v),
                })
                .collect();
            pos.push((
                "rdfs:range".into(),
                vec![format!(
                    "[ a rdfs:Datatype ; owl:oneOf ( {} ) ]",
                    list.join(" ")
                )],
            ));
        } else if let [one] = prop_ranges.as_slice() {
            pos.push(("rdfs:range".into(), vec![(*one).to_string()]));
        }
        block(out, &own_prop(pn), &pos);
    }

    let inverse_pairs = ir.schema.inverse_pairs();
    for rt in &ir.schema.relation_types {
        let mut types: Vec<String> = vec!["rdf:Property".into(), "owl:ObjectProperty".into()];
        if let Some(card) = ir.schema.cardinality_of(&rt.name) {
            if card.single_target() {
                types.push("owl:FunctionalProperty".into());
            }
            if card.single_source() {
                types.push("owl:InverseFunctionalProperty".into());
            }
        }
        if ir.schema.constraints.iter().any(|c| {
            ConstraintKind::parse(&c.kind) == Some(ConstraintKind::Irreflexive)
                && c.target == rt.name
        }) {
            types.push("owl:IrreflexiveProperty".into());
        }
        if ir.schema.constraints.iter().any(|c| {
            ConstraintKind::parse(&c.kind) == Some(ConstraintKind::Asymmetric)
                && c.target == rt.name
        }) {
            types.push("owl:AsymmetricProperty".into());
        }
        if ir.schema.relation_is(&rt.name, ConstraintKind::Reflexive) {
            types.push("owl:ReflexiveProperty".into());
        }
        if ir.schema.relation_is(&rt.name, ConstraintKind::Symmetric) {
            types.push("owl:SymmetricProperty".into());
        }
        if ir.schema.relation_is(&rt.name, ConstraintKind::Transitive) {
            types.push("owl:TransitiveProperty".into());
        }
        let mut pos: Vec<(String, Vec<String>)> = vec![
            ("a".into(), types),
            ("rdfs:label".into(), vec![literal(&rt.name)]),
        ];
        // Each `inverse_of` pair once, on the relation it was stated on.
        let inverses: Vec<String> = inverse_pairs
            .iter()
            .filter(|(a, _)| *a == rt.name)
            .map(|(_, b)| own_verb(b))
            .collect();
        if !inverses.is_empty() {
            pos.push(("owl:inverseOf".into(), inverses));
        }
        pos.extend(name_pos(&rt.name, rt.label.as_deref(), &[]));
        // Column names for the relation's other end, for a lossless reread.
        if !rt.aliases.is_empty() {
            pos.push((
                "skos:altLabel".into(),
                rt.aliases.iter().map(|a| literal(a)).collect(),
            ));
        }
        if !rt.disjoint_with.is_empty() {
            pos.push((
                "owl:propertyDisjointWith".into(),
                rt.disjoint_with.iter().map(|d| own_verb(d)).collect(),
            ));
        }
        let chains: Vec<String> = ir
            .schema
            .constraints
            .iter()
            .filter(|c| {
                ConstraintKind::parse(&c.kind) == Some(ConstraintKind::PropertyChain)
                    && c.target == rt.name
            })
            .map(|c| c.chain())
            .filter(|ch| ch.len() >= 2)
            .map(|ch| {
                let items: Vec<String> = ch.iter().map(|p| own_verb(p)).collect();
                format!("( {} )", items.join(" "))
            })
            .collect();
        if !chains.is_empty() {
            pos.push(("owl:propertyChainAxiom".into(), chains));
        }
        if let Some(d) = &rt.description {
            pos.push(("rdfs:comment".into(), vec![literal(d)]));
        }
        if rt.source != "*" {
            pos.push(("rdfs:domain".into(), vec![own_class(&rt.source)]));
        }
        if rt.target != "*" {
            pos.push(("rdfs:range".into(), vec![own_class(&rt.target)]));
        }
        if let Some(s) = &rt.subclass_of {
            pos.push(("rdfs:subPropertyOf".into(), vec![own_verb(s)]));
        }
        let mut eq: Vec<String> = Vec::new();
        let own_iri = own_verb_iri(&rt.name);
        if let Some(i) = rt.iri.as_ref().filter(|i| **i != own_iri) {
            eq.push(iri(i));
        }
        eq.extend(rt.same_as.iter().map(|s| iri(s)));
        if !eq.is_empty() {
            pos.push(("owl:equivalentProperty".into(), eq));
        }
        block(out, &own_verb(&rt.name), &pos);
    }

    // Each `different_from` constraint is an `owl:AllDifferent` whose members are
    // individuals of that class. The name is `rdfs:label`, so a space survives a reload.
    let mut individual = 0usize;
    for (i, c) in ir.schema.constraints.iter().enumerate() {
        if ConstraintKind::parse(&c.kind) != Some(ConstraintKind::DifferentFrom) {
            continue;
        }
        let members = c.members();
        if members.len() < 2 {
            continue;
        }
        let mut refs = Vec::with_capacity(members.len());
        for name in members {
            individual += 1;
            let id = format!("ind-{individual}");
            let node = term("oa", &ns.vocab, &id);
            block(
                out,
                &node,
                &[
                    ("a".into(), vec![own_class(&c.target)]),
                    ("rdfs:label".into(), vec![literal(name)]),
                ],
            );
            refs.push(node);
        }
        block(
            out,
            &format!("_:ad{i}"),
            &[
                ("a".into(), vec!["owl:AllDifferent".into()]),
                (
                    "owl:distinctMembers".into(),
                    vec![format!("( {} )", refs.join(" "))],
                ),
            ],
        );
    }
    write_shapes(out, &ir, &ns, &class, &verb, &own_class, &own_prop);
    Ok(())
}

/// A range bound or `sh:in` value as a Turtle literal of the property's XSD type.
fn typed_literal(v: &Value, range: &str) -> String {
    match v {
        Value::Number(n) if n.is_i64() || n.is_u64() => {
            format!("{}^^xsd:integer", literal(&n.to_string()))
        }
        Value::Number(n) => format!("{}^^xsd:decimal", literal(&n.to_string())),
        Value::String(s) if range != "xsd:string" => format!("{}^^{range}", literal(s)),
        Value::String(s) => literal(s),
        other => literal(&other.to_string()),
    }
}

/// One `sh:NodeShape` per entity type with rules: targets the run's class (and the public
/// class its facts are typed with), one `sh:property` block per
/// [`crate::schema::shacl::PropertyShape`].
fn write_shapes(
    out: &mut String,
    ir: &OntologyIR,
    ns: &Ns,
    class: &dyn Fn(&str) -> String,
    verb: &dyn Fn(&str) -> String,
    own_class: &dyn Fn(&str) -> String,
    own_prop: &dyn Fn(&str) -> String,
) {
    let shapes = crate::schema::shacl::property_shapes(&ir.schema);
    if shapes.is_empty() {
        return;
    }
    let mut written = 0usize;
    for et in &ir.schema.entity_types {
        // One `# ...` line above the shape per pattern MOL's XPath regex does not read.
        let mut comments: Vec<String> = Vec::new();
        let blocks: Vec<String> = shapes
            .iter()
            .filter(|s| s.entity_type == et.name)
            .map(|s| {
                let mut facets: Vec<String> = Vec::new();
                let path = if s.relation {
                    verb(&s.path)
                } else {
                    own_prop(&s.path)
                };
                facets.push(if s.inverse {
                    format!("sh:path [ sh:inversePath {path} ]")
                } else {
                    format!("sh:path {path}")
                });
                let range = et
                    .properties
                    .get(&s.path)
                    .map(|d| xsd_range(&d.prop_type))
                    .unwrap_or("xsd:string");
                if let Some(q) = &s.qualified_class {
                    // A class-qualified `relation_count`: only edges that end at a `q` count.
                    facets.push(format!("sh:qualifiedValueShape [ sh:class {} ]", class(q)));
                    if let Some(n) = s.min_count {
                        facets.push(format!("sh:qualifiedMinCount {n}"));
                    }
                    if let Some(n) = s.max_count {
                        facets.push(format!("sh:qualifiedMaxCount {n}"));
                    }
                    return format!("[ {} ]", facets.join(" ; "));
                }
                if s.relation {
                    let far = ir
                        .schema
                        .relation_types
                        .iter()
                        .find(|r| r.name == s.path)
                        .map(|r| if s.inverse { &r.source } else { &r.target });
                    if let Some(f) = far.filter(|f| *f != "*") {
                        facets.push(format!("sh:class {}", class(f)));
                    }
                }
                if let Some(n) = s.min_count {
                    facets.push(format!("sh:minCount {n}"));
                }
                if let Some(n) = s.max_count {
                    facets.push(format!("sh:maxCount {n}"));
                }
                if let Some(vals) = &s.values {
                    let items: Vec<String> = vals
                        .iter()
                        .map(|v| typed_literal(&Value::String(v.clone()), range))
                        .collect();
                    facets.push(format!("sh:in ( {} )", items.join(" ")));
                }
                for (facet, v) in s.range_facets() {
                    let lit = if facet.ends_with("Length") {
                        v.to_string()
                    } else {
                        typed_literal(v, range)
                    };
                    facets.push(format!("sh:{facet} {lit}"));
                }
                if let Some(p) = &s.pattern {
                    let flags = p.get("flags").and_then(Value::as_str);
                    if let Some(re) = p.get("pattern").and_then(Value::as_str) {
                        facets.push(format!("sh:pattern {}", literal(re)));
                        let unread = crate::schema::shacl::xpath_unread(re, flags);
                        if !unread.is_empty() {
                            tracing::warn!(
                                format = "turtle",
                                target = %format!("{}.{}", s.entity_type, s.path),
                                pattern = re,
                                syntax = %unread.join(", "),
                                "SHACL: sh:pattern uses syntax outside XPath regex; Meta Ontology Lean will not read it"
                            );
                            // One line whatever the schema names hold (as `mermaid::comment`
                            // and Meta Ontology Lean's `cwCommentText`, MOL-161).
                            comments.push(format!(
                                "# sh:pattern on {}.{} uses {}, which XPath regex (Meta Ontology Lean) does not read",
                                one_line(&s.entity_type),
                                one_line(&s.path),
                                one_line(&unread.join(", "))
                            ));
                        }
                    }
                    if let Some(f) = flags {
                        facets.push(format!("sh:flags {}", literal(f)));
                    }
                }
                if let Some((facet, other)) = s.less_than_facet() {
                    facets.push(format!("sh:{facet} {}", own_prop(other)));
                }
                format!("[ {} ]", facets.join(" ; "))
            })
            .collect();
        if blocks.is_empty() {
            continue;
        }
        written += 1;
        let mut targets = vec![own_class(&et.name)];
        let public = class(&et.name);
        if !targets.contains(&public) {
            targets.push(public);
        }
        let name = crate::schema::shacl::shape_name(&ir.schema, &et.name);
        for c in &comments {
            out.push_str(c);
            out.push('\n');
        }
        // One block per line: `sh:property [ ... ] ,\n        [ ... ]`.
        let blocks = vec![blocks.join(" ,\n        ")];
        block(
            out,
            &term("oa", &ns.vocab, &name),
            &[
                ("a".into(), vec!["sh:NodeShape".into()]),
                ("sh:targetClass".into(), targets),
                ("sh:property".into(), blocks),
            ],
        );
    }
    tracing::debug!(
        format = "turtle",
        shapes = written,
        property_shapes = shapes.len(),
        "SHACL shapes written"
    );
}

/// `text` with each `\r` and `\n` as a space, so a `#` comment stays on its line.
fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ir::Provenance;
    use crate::schema::{turtle as schema_turtle, Cardinality, OntologySchema};
    use crate::serializer::json_ld::DEFAULT_BASE_IRI;
    use serde_json::json;

    #[test]
    fn escapes_literals_and_iris() {
        assert_eq!(literal("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
        assert_eq!(iri("urn:x y>"), "<urn:x%20y%3E>");
        assert_eq!(term("oa", "urn:v:", "has name"), "<urn:v:has%20name>");
        assert_eq!(term("oa", "urn:v:", "works_at"), "oa:works_at");
    }

    #[test]
    fn emits_owl_rules_on_own_vocab_only_and_roundtrips() {
        let schema: OntologySchema = serde_json::from_value(json!({
            "entity_types": [
                {
                    "name": "Agent",
                    "description": "An active party",
                    "properties": {
                        "name": {"type": "string"}
                    }
                },
                {
                    "name": "Person",
                    "subclass_of": "Agent",
                    "iri": "https://schema.org/Person",
                    "same_as": ["http://xmlns.com/foaf/0.1/Person"],
                    "disjoint_with": ["Company"],
                    "keys": ["email"],
                    "properties": {
                        "name": {"type": "string"},
                        "email": {"type": "string"},
                        "level": {"type": "string", "enum_values": ["junior", "senior"]},
                        "rank": {"type": "integer", "enum_values": ["1", "2"]}
                    }
                },
                {
                    "name": "Company",
                    "iri": "https://schema.org/Organization",
                    "disjoint_with": ["Person"],
                    "properties": {
                        "name": {"type": "string"}
                    }
                }
            ],
            "relation_types": [
                {
                    "name": "ASSOCIATED_WITH",
                    "source": "Agent",
                    "target": "Company"
                },
                {
                    "name": "WORKS_FOR",
                    "description": "Employment link",
                    "source": "Person",
                    "target": "Company",
                    "subclass_of": "ASSOCIATED_WITH",
                    "cardinality": "many_to_one",
                    "iri": "https://schema.org/worksFor",
                    "same_as": ["http://example.org/employedBy"]
                },
                {
                    "name": "OWNS_BADGE",
                    "source": "Person",
                    "target": "Company",
                    "cardinality": "one_to_one"
                },
                {
                    "name": "EMPLOYED",
                    "source": "Company",
                    "target": "Person",
                    "cardinality": "one_to_many"
                },
                {
                    "name": "MENTORS",
                    "source": "Person",
                    "target": "Person"
                }
            ],
            "constraints": [
                {"kind": "irreflexive", "target": "MENTORS"}
            ]
        }))
        .unwrap();
        schema.validate().unwrap();

        let meta: crate::ir::ExtractionMeta = serde_json::from_value(json!({
            "input_modality": "text",
            "schema_mode": "strict",
            "extraction_strategy": "test",
            "cache_hit": false,
            "provider": "test",
            "model_used": "test",
            "elapsed_ms": 0
        }))
        .unwrap();
        let ir = OntologyIR {
            meta,
            schema,
            entities: Vec::new(),
            relations: Vec::new(),
            proposed_extensions: crate::ir::ProposedExtensions::default(),
            source: crate::ir::SourceMetadata::default(),
            passages: Vec::new(),
            glossary: Vec::new(),
            held: Vec::new(),
        };

        let ttl = serialize(&ir, DEFAULT_BASE_IRI);

        // Must parse as valid RDF 1.1 Turtle.
        let flat_triples = schema_turtle::parse_triples(&ttl).expect("valid Turtle");
        // Public IRIs must never be subjects of schema rules.
        for (s, p, _) in &flat_triples {
            if s.starts_with("https://schema.org/") || s.starts_with("http://xmlns.com/") {
                panic!("public IRI {s} polluted with predicate {p}");
            }
        }
        // Check equivalentClass / equivalentProperty triples on own vocabulary.
        let eq_class = format!("{OWL}equivalentClass");
        let eq_prop = format!("{OWL}equivalentProperty");
        assert!(flat_triples.iter().any(|(s, p, o)| {
            s == "urn:ontology-anything:vocab:Person"
                && p == &eq_class
                && o == "https://schema.org/Person"
        }));
        assert!(flat_triples.iter().any(|(s, p, o)| {
            s == "urn:ontology-anything:vocab:Person"
                && p == &eq_class
                && o == "http://xmlns.com/foaf/0.1/Person"
        }));
        assert!(flat_triples.iter().any(|(s, p, o)| {
            s == "urn:ontology-anything:vocab:works_for"
                && p == &eq_prop
                && o == "https://schema.org/worksFor"
        }));
        assert!(flat_triples.iter().any(|(s, p, o)| {
            s == "urn:ontology-anything:vocab:works_for"
                && p == &eq_prop
                && o == "http://example.org/employedBy"
        }));

        // Round-trip through `schema::turtle::parse_terms` -> `schema_from_triples`.
        let terms = schema_turtle::parse_terms(&ttl).expect("valid Turtle terms");
        let (rt_schema, warnings) = schema_turtle::schema_from_triples(terms, "Turtle").unwrap();
        for rule in [
            "disjointWith",
            "hasKey",
            "Functional",
            "Irreflexive",
            "oneOf",
        ] {
            assert!(
                !warnings.iter().any(|w| w.contains(rule)),
                "round-trip should read {rule}: {warnings:?}"
            );
        }

        let rt_person = rt_schema
            .entity_types
            .iter()
            .find(|e| e.name == "Person")
            .unwrap();
        assert_eq!(rt_person.subclass_of.as_deref(), Some("Agent"));
        assert_eq!(rt_person.disjoint_with, vec!["Company"]);
        assert_eq!(rt_person.keys, vec!["email"]);
        assert!(rt_person
            .same_as
            .contains(&"https://schema.org/Person".to_string()));
        assert!(rt_person
            .same_as
            .contains(&"http://xmlns.com/foaf/0.1/Person".to_string()));
        assert_eq!(
            rt_person.properties["level"].enum_values,
            Some(vec!["junior".into(), "senior".into()])
        );
        assert_eq!(rt_person.properties["rank"].prop_type, "integer");
        assert_eq!(
            rt_person.properties["rank"].enum_values,
            Some(vec!["1".into(), "2".into()])
        );

        let rt_works_for = rt_schema
            .relation_types
            .iter()
            .find(|r| r.name == "WORKS_FOR")
            .unwrap();
        assert_eq!(rt_works_for.subclass_of.as_deref(), Some("ASSOCIATED_WITH"));
        assert!(rt_works_for
            .same_as
            .contains(&"https://schema.org/worksFor".to_string()));
        assert!(rt_works_for
            .same_as
            .contains(&"http://example.org/employedBy".to_string()));

        assert_eq!(
            rt_schema.cardinality_of("WORKS_FOR"),
            Some(Cardinality::ManyToOne)
        );
        assert_eq!(
            rt_schema.cardinality_of("OWNS_BADGE"),
            Some(Cardinality::OneToOne)
        );
        assert_eq!(
            rt_schema.cardinality_of("EMPLOYED"),
            Some(Cardinality::OneToMany)
        );
        assert!(rt_schema
            .constraints
            .iter()
            .any(|c| c.kind == "irreflexive" && c.target == "MENTORS"));
    }

    fn kin_ir() -> OntologyIR {
        let schema: OntologySchema = serde_json::from_value(json!({
            "entity_types": [{"name": "Person", "properties": {"name": {"type": "string"}}}],
            "relation_types": [
                {"name": "HAS_PARENT", "source": "Person", "target": "Person",
                 "iri": "http://example.org/kin#hasParent", "disjoint_with": ["HAS_CHILD", "HAS_SPOUSE"]},
                {"name": "HAS_CHILD", "source": "Person", "target": "Person"},
                {"name": "HAS_SPOUSE", "source": "Person", "target": "Person"},
                {"name": "HAS_BROTHER", "source": "Person", "target": "Person"},
                {"name": "HAS_UNCLE", "source": "Person", "target": "Person",
                 "iri": "http://example.org/kin#hasUncle"},
                {"name": "HAS_GREAT_UNCLE", "source": "Person", "target": "Person"}
            ],
            "constraints": [
                {"kind": "asymmetric", "target": "HAS_PARENT"},
                {"kind": "property_chain", "target": "HAS_UNCLE", "params": {"chain": ["HAS_PARENT", "HAS_BROTHER"]}},
                {"kind": "property_chain", "target": "HAS_GREAT_UNCLE", "params": {"chain": ["HAS_PARENT", "HAS_PARENT", "HAS_BROTHER"]}}
            ]
        }))
        .unwrap();
        schema.validate().unwrap();
        let meta: crate::ir::ExtractionMeta = serde_json::from_value(json!({
            "input_modality": "text", "schema_mode": "strict", "extraction_strategy": "test",
            "cache_hit": false, "provider": "test", "model_used": "test", "elapsed_ms": 0
        }))
        .unwrap();
        OntologyIR {
            meta,
            schema,
            entities: Vec::new(),
            relations: Vec::new(),
            proposed_extensions: crate::ir::ProposedExtensions::default(),
            source: crate::ir::SourceMetadata::default(),
            passages: Vec::new(),
            glossary: Vec::new(),
            held: Vec::new(),
        }
    }

    /// The relation rules of a schema read back: sorted `disjoint_with` per relation and
    /// `(kind, target, params)` constraints, sorted.
    fn rules_of(s: &OntologySchema) -> Value {
        let mut rts: Vec<Value> = s
            .relation_types
            .iter()
            .map(|r| {
                let mut d = r.disjoint_with.clone();
                d.sort();
                json!([r.name, d])
            })
            .collect();
        rts.sort_by_key(|v| v.to_string());
        let mut cs: Vec<Value> = s
            .constraints
            .iter()
            .map(|c| json!([c.kind, c.target, c.params]))
            .collect();
        cs.sort_by_key(|v| v.to_string());
        json!([rts, cs])
    }

    #[test]
    fn writes_property_chain_disjoint_and_asymmetric_rules_and_reads_them_back() {
        let ir = kin_ir();
        let ttl = serialize(&ir, DEFAULT_BASE_IRI);
        assert!(
            ttl.contains("owl:propertyDisjointWith oa:has_child , oa:has_spouse"),
            "{ttl}"
        );
        assert!(
            ttl.contains("owl:propertyChainAxiom ( oa:has_parent oa:has_brother )"),
            "{ttl}"
        );
        assert!(
            ttl.contains("owl:propertyChainAxiom ( oa:has_parent oa:has_parent oa:has_brother )"),
            "{ttl}"
        );
        assert!(ttl.contains("owl:AsymmetricProperty"), "{ttl}");
        let flat = schema_turtle::parse_triples(&ttl).expect("valid Turtle");
        for (s, p, _) in &flat {
            assert!(
                !s.starts_with("http://example.org/kin#"),
                "public IRI {s} got {p}"
            );
        }
        let terms = schema_turtle::parse_terms(&ttl).unwrap();
        let (back, w) = schema_turtle::schema_from_triples(terms, "Turtle").unwrap();
        assert!(w.is_empty(), "{w:?}");
        back.validate().unwrap();
        assert_eq!(rules_of(&back), rules_of(&ir.schema));
        let report = crate::serializer::loss_report::compute_loss_report(
            &ir,
            crate::schema::OutputFormat::Turtle,
            &Value::String(ttl),
        );
        for f in ["property_disjoint_with", "property_chain", "asymmetric"] {
            assert!(
                report.preserved_features.contains(&f.to_string()),
                "{report:?}"
            );
        }
        assert!(report.lossless, "{report:?}");
    }

    /// A schema with every rule SHACL carries, and one (on a relation property) it does not.
    pub(crate) fn shapes_ir() -> OntologyIR {
        let mut ir = kin_ir();
        ir.schema = serde_json::from_value(json!({
            "entity_types": [
                {"name": "Person", "iri": "https://schema.org/Person", "properties": {
                    "name": {"type": "string", "required": true},
                    "email": {"type": "string"},
                    "age": {"type": "integer"},
                    "score": {"type": "number"},
                    "code": {"type": "string"},
                    "born": {"type": "date"},
                    "status": {"type": "string", "enum_values": ["active", "retired"]},
                    "level": {"type": "integer"}
                }},
                {"name": "Company", "properties": {"name": {"type": "string"}}}
            ],
            "relation_types": [
                {"name": "WORKS_FOR", "source": "Person", "target": "Company",
                 "cardinality": "many_to_one", "iri": "https://schema.org/worksFor",
                 "properties": {"since": {"type": "date"}}},
                {"name": "MENTORS", "source": "Person", "target": "Person"},
                {"name": "OWNS", "source": "Company", "target": "Company", "cardinality": "one_to_many"}
            ],
            "constraints": [
                {"kind": "required", "target": "Person.email"},
                {"kind": "pattern", "target": "Person.email", "params": {"pattern": "^[a-z.]+@x\\.org$", "flags": "i"}},
                {"kind": "range", "target": "Person.age", "params": {"min": 0, "max": 150}},
                {"kind": "range", "target": "Person.score", "params": {"min": 0, "min_exclusive": true, "max": 1.5, "max_exclusive": true}},
                {"kind": "range", "target": "Person.code", "params": {"min_length": 2, "max_length": 4}},
                {"kind": "range", "target": "Person.born", "params": {"min": "1900-01-01"}},
                {"kind": "enum", "target": "Person.level", "params": {"values": [1, 2, 3]}},
                {"kind": "relation_count", "target": "Company", "params": {"relation": "WORKS_FOR", "min": 1, "direction": "in"}},
                {"kind": "relation_count", "target": "Person", "params": {"relation": "MENTORS", "min": 1, "max": 3}},
                {"kind": "range", "target": "WORKS_FOR.since", "params": {"min": "2000-01-01"}}
            ]
        }))
        .unwrap();
        ir.schema.validate().unwrap();
        ir
    }

    #[test]
    fn writes_value_rules_as_shacl_shapes_and_reads_the_same_rules_back() {
        let ir = shapes_ir();
        let want = crate::schema::shacl::property_shapes(&ir.schema);
        // name, email, age, score, code, born, status, level, WORKS_FOR, MENTORS on Person;
        // WORKS_FOR (inverse) and OWNS (inverse) on Company. The relation property rule has
        // no shape.
        assert_eq!(want.len(), 12, "{want:#?}");
        let ttl = serialize(&ir, DEFAULT_BASE_IRI);
        for line in [
            "oa:PersonShape a sh:NodeShape ;",
            "sh:targetClass oa:Person , <https://schema.org/Person> ;",
            "[ sh:path oa:score ; sh:minExclusive \"0\"^^xsd:integer ; sh:maxExclusive \"1.5\"^^xsd:decimal ]",
            "[ sh:path oa:code ; sh:minLength 2 ; sh:maxLength 4 ]",
            "[ sh:path oa:born ; sh:minInclusive \"1900-01-01\"^^xsd:date ]",
            "[ sh:path oa:level ; sh:in ( \"1\"^^xsd:integer \"2\"^^xsd:integer \"3\"^^xsd:integer ) ]",
            "sh:flags \"i\"",
            "[ sh:path <https://schema.org/worksFor> ; sh:class oa:Company ; sh:maxCount 1 ]",
            "[ sh:path [ sh:inversePath <https://schema.org/worksFor> ] ; sh:class <https://schema.org/Person> ; sh:minCount 1 ]",
            "[ sh:path oa:mentors ; sh:class <https://schema.org/Person> ; sh:minCount 1 ; sh:maxCount 3 ]",
            "[ sh:path [ sh:inversePath oa:owns ] ; sh:class oa:Company ; sh:maxCount 1 ]",
        ] {
            assert!(ttl.contains(line), "missing {line}\n{ttl}");
        }
        let flat = schema_turtle::parse_triples(&ttl).expect("valid Turtle");
        for (s, p, _) in &flat {
            assert!(
                !s.starts_with("https://schema.org/"),
                "public IRI {s} got {p}"
            );
        }
        let terms = schema_turtle::parse_terms(&ttl).unwrap();
        let (back, w) = schema_turtle::schema_from_triples(terms, "Turtle").unwrap();
        // A name on two types is an `owl:unionOf` domain, read by the shape, not by OWL.
        assert!(!w.iter().any(|x| x.contains("sh:")), "{w:?}");
        back.validate().unwrap();
        assert_eq!(crate::schema::shacl::property_shapes(&back), want);
        // The rules hold in the schema read back, not only in its shape list.
        let person = back
            .entity_types
            .iter()
            .find(|e| e.name == "Person")
            .unwrap();
        assert!(person.properties["name"].required);
        assert_eq!(
            person.properties["status"].enum_values,
            Some(vec!["active".to_string(), "retired".to_string()])
        );
        assert!(back.constraints.iter().any(|c| c.kind == "range"
            && c.target == "Person.score"
            && c.params
                == json!({"min": 0, "min_exclusive": true, "max": 1.5, "max_exclusive": true})));
    }

    #[test]
    fn writes_every_locator_and_quote_and_parses_back() {
        let mut ir = kin_ir();
        let prov = |page: u32, quote: &str| {
            let mut p = Provenance::empty(crate::ir::Modality::Text);
            p.doc.page = Some(page);
            p.evidence = Some(quote.into());
            p.verified = Some(true);
            p
        };
        let mut rejected = prov(4, "not in the source");
        rejected.verified = Some(false);
        let person = |id: &str, name: &str, provenance: Vec<Provenance>| crate::ir::Entity {
            typed_by_source: false,
            id: id.into(),
            entity_type: "Person".into(),
            properties: [("name".to_string(), json!(name))].into_iter().collect(),
            aliases: Vec::new(),
            provenance,
            confidence: None,
            lineage: None,
            status: None,
            retracted_reason: None,
        };
        ir.entities = vec![
            person(
                "a",
                "Ann",
                vec![
                    prov(3, "Ann, \"the elder\""),
                    prov(9, "Ann again"),
                    rejected,
                ],
            ),
            person("b", "Bo", vec![prov(3, "Bo")]),
        ];
        ir.relations = vec![crate::ir::Relation {
            roles: Default::default(),
            id: "r".into(),
            relation_type: "HAS_PARENT".into(),
            source_id: "b".into(),
            target_id: "a".into(),
            properties: Default::default(),
            provenance: vec![prov(9, "Bo is Ann's son")],
            confidence: None,
            lineage: None,
            status: None,
            retracted_reason: None,
        }];
        let ttl = serialize(&ir, DEFAULT_BASE_IRI);
        assert!(
            ttl.contains("oa:evidence \"Ann, \\\"the elder\\\"\" , \"Ann again\""),
            "{ttl}"
        );
        // Every place, that of the rejected quote too; only the quote is left out.
        assert!(
            ttl.contains("oa:locator \"page 3\" , \"page 9\" , \"page 4\""),
            "{ttl}"
        );
        assert!(!ttl.contains("not in the source"), "{ttl}");
        // The relation has nothing but provenance, and still gets its statement.
        assert!(ttl.contains("a rdf:Statement"), "{ttl}");
        assert!(schema_turtle::parse_terms(&ttl).is_ok(), "{ttl}");
        let flat = schema_turtle::parse_triples(&ttl).unwrap();
        let locators = flat.iter().filter(|(_, p, _)| p.ends_with("vocab:locator"));
        assert_eq!(locators.count(), 5, "{ttl}");
        let report = crate::serializer::loss_report::compute_loss_report(
            &ir,
            crate::schema::OutputFormat::Turtle,
            &Value::String(ttl),
        );
        assert_eq!(report.provenance_locators.kept, 5, "{report:?}");
        assert_eq!(report.provenance_evidence.kept, 4, "{report:?}");
        assert!(report.lossless, "{report:?}");
    }

    #[test]
    fn pattern_comment_stays_on_one_line_for_multiline_schema_names() {
        let ty = "Doc\n/-x-/\r\nINJECTED";
        let schema: OntologySchema = serde_json::from_value(json!({
            "entity_types": [{
                "name": ty,
                "properties": {"code\nINJECTED": {"type": "string"}}
            }],
            "relation_types": [],
            "constraints": [{
                "kind": "pattern",
                "target": format!("{ty}.code\nINJECTED"),
                "params": {"pattern": "^\\p{Lu}+$"}
            }]
        }))
        .unwrap();
        let mut ir = kin_ir();
        ir.schema = schema;
        let ttl = serialize(&ir, DEFAULT_BASE_IRI);
        let comment = ttl
            .lines()
            .find(|l| l.starts_with("# sh:pattern on "))
            .unwrap_or_else(|| panic!("no sh:pattern comment:\n{ttl}"));
        assert_eq!(
            comment,
            "# sh:pattern on Doc /-x-/  INJECTED.code INJECTED uses \\p{..}, which XPath regex (Meta Ontology Lean) does not read"
        );
        assert!(
            !ttl.lines().any(|l| l.trim_start().starts_with("INJECTED")),
            "{ttl}"
        );
    }
}
