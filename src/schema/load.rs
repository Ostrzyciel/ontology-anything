//! One schema loader for the CLI (`--schema`), HTTP and gRPC (`ontology_schema` given as
//! text or as a JSON value). The format is told from the content; the file extension
//! only settles what the content leaves open. Every reader returns the same
//! [`OntologySchema`] plus one warning per kind of rule it could not hold.

use serde_json::Value;

use super::{
    aom, graphql, jsonld, jsonschema, linkml, ogs, owl, prose, rdfxml, sql, turtle, xml,
    EntityTypeDef, IriSource, OntologySchema, PropertyDef, RelationTypeDef, SchemaConstraint,
    SchemaLineage, SchemaOrigin,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaFormat {
    /// This engine's own schema, in JSON.
    Json,
    /// This engine's own schema, in YAML.
    Yaml,
    AomExport,
    Turtle,
    NTriples,
    RdfXml,
    JsonLd,
    OwlXml,
    OwlFunctional,
    Manchester,
    SqlDdl,
    JsonSchema,
    GraphqlSdl,
    /// Plain English sentences (`A Customer has a name and an email (key).`).
    Prose,
    /// A LinkML schema (YAML or JSON).
    LinkMl,
    /// A Neo4j Ontology Graph Specification (OGS) model (YAML or JSON).
    Ogs,
}

impl SchemaFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Yaml => "yaml",
            Self::AomExport => "auto-ontology-mcp export",
            Self::Turtle => "turtle",
            Self::NTriples => "n-triples",
            Self::RdfXml => "rdf/xml",
            Self::JsonLd => "json-ld",
            Self::OwlXml => "owl/xml",
            Self::OwlFunctional => "owl functional syntax",
            Self::Manchester => "manchester owl syntax",
            Self::SqlDdl => "sql ddl",
            Self::JsonSchema => "json schema",
            Self::GraphqlSdl => "graphql sdl",
            Self::Prose => "plain english",
            Self::LinkMl => "linkml",
            Self::Ogs => "neo4j ogs",
        }
    }
}

/// What a schema file can be, for error messages and `--help`.
pub const FORMATS_HELP: &str = "this engine's schema (JSON or YAML), an auto-ontology-mcp export, \
Turtle, N-Triples, RDF/XML, JSON-LD, OWL/XML, OWL Functional Syntax, Manchester OWL Syntax, \
SQL DDL, JSON Schema, GraphQL SDL, LinkML, a Neo4j OGS model or plain English sentences (`A Customer has a name and an email (key).`)";

const MANCHESTER_FRAMES: &[&str] = &[
    "Prefix:",
    "Ontology:",
    "Class:",
    "ObjectProperty:",
    "DataProperty:",
    "AnnotationProperty:",
    "Individual:",
    "Datatype:",
    "DisjointClasses:",
    "EquivalentClasses:",
    "DisjointProperties:",
    "EquivalentProperties:",
    "SameIndividual:",
    "DifferentIndividuals:",
];

/// The first line that is not blank and not a `#` comment.
fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .unwrap_or("")
}

fn looks_like_ntriples(line: &str) -> bool {
    if line.starts_with("_:") {
        return true;
    }
    let Some(rest) = line.strip_prefix('<') else {
        return false;
    };
    let Some(end) = rest.find('>') else {
        return false;
    };
    let iri = &rest[..end];
    !iri.is_empty()
        && !iri.contains(char::is_whitespace)
        && iri.contains(':')
        && rest[end + 1..].trim_start().starts_with(['<', '_'])
}

/// The JSON-shaped formats, told apart by their keys.
/// `yaml` names the format of this engine's own schema when no other shape matches.
pub fn value_format(v: &Value, yaml: bool) -> SchemaFormat {
    if jsonld::looks_like_jsonld(v) {
        SchemaFormat::JsonLd
    } else if aom::looks_like_aom_schema(v) {
        SchemaFormat::AomExport
    } else if jsonschema::looks_like_json_schema(v) {
        SchemaFormat::JsonSchema
    } else if linkml::looks_like_linkml(v) {
        SchemaFormat::LinkMl
    } else if ogs::looks_like_ogs(v) {
        SchemaFormat::Ogs
    } else if yaml {
        SchemaFormat::Yaml
    } else {
        SchemaFormat::Json
    }
}

/// The format of schema text `raw`; `ext` (lowercase, no dot, may be empty) is used only
/// when the content does not decide.
pub fn detect(raw: &str, ext: &str) -> SchemaFormat {
    let t = raw.trim_start_matches('\u{feff}').trim_start();
    let line = first_line(t);
    if t.starts_with('{') || t.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            return value_format(&v, false);
        }
    }
    if looks_like_ntriples(line) {
        return SchemaFormat::NTriples;
    }
    if t.starts_with('<') {
        if let Some(root) = xml::root_name(t) {
            let local = root.rsplit(':').next().unwrap_or(&root);
            if local == "RDF" || (local != "Ontology" && t.contains(turtle::RDF)) {
                return SchemaFormat::RdfXml;
            }
            if local == "Ontology" {
                // `<Ontology xmlns="…owl#">` and `<owl:Ontology xmlns:owl="…owl#">` are OWL/XML;
                // `<owl:Ontology>` with the RDF namespace is RDF/XML.
                return if root.contains(':') && t.contains(turtle::RDF) {
                    SchemaFormat::RdfXml
                } else {
                    SchemaFormat::OwlXml
                };
            }
            return if ext == "owx" {
                SchemaFormat::OwlXml
            } else {
                SchemaFormat::RdfXml
            };
        }
    }
    if turtle::looks_like_turtle(t) {
        return SchemaFormat::Turtle;
    }
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.starts_with("Prefix(") || compact.starts_with("Ontology(") {
        return SchemaFormat::OwlFunctional;
    }
    if line
        .split_whitespace()
        .next()
        .is_some_and(|w| MANCHESTER_FRAMES.contains(&w))
    {
        return SchemaFormat::Manchester;
    }
    if sql::looks_like_sql(t) {
        return SchemaFormat::SqlDdl;
    }
    if graphql::looks_like_graphql(t) {
        return SchemaFormat::GraphqlSdl;
    }
    match ext {
        "ttl" | "turtle" | "n3" | "owl" => SchemaFormat::Turtle,
        "nt" => SchemaFormat::NTriples,
        "rdf" | "xml" => SchemaFormat::RdfXml,
        "owx" => SchemaFormat::OwlXml,
        "ofn" => SchemaFormat::OwlFunctional,
        "omn" => SchemaFormat::Manchester,
        "sql" | "ddl" => SchemaFormat::SqlDdl,
        "graphql" | "gql" => SchemaFormat::GraphqlSdl,
        "jsonld" => SchemaFormat::JsonLd,
        "json" => SchemaFormat::Json,
        _ if prose::looks_like_prose(t) => SchemaFormat::Prose,
        _ => match serde_yaml::from_str::<Value>(t) {
            Ok(v) if v.is_object() => value_format(&v, true),
            _ => SchemaFormat::Yaml,
        },
    }
}

/// Reads schema text in any supported format. Returns the schema (inheritance not yet
/// expanded), the rules it could not hold, and the format it was read as.
pub fn schema_from_text(
    raw: &str,
    ext: &str,
) -> Result<(OntologySchema, Vec<String>, SchemaFormat), String> {
    schema_from_text_with_lineage(raw, ext).map(|(s, w, f, _)| (s, w, f))
}

/// [`schema_from_text`] plus what the file says it was made from ([`schema_lineage`])
/// and what its export left out ([`schema_not_exported`]).
pub fn schema_from_text_with_lineage(
    raw: &str,
    ext: &str,
) -> Result<(OntologySchema, Vec<String>, SchemaFormat, SchemaOrigin), String> {
    let format = detect(raw, ext);
    let raw = raw.trim_start_matches('\u{feff}');
    let (schema, warnings) = match format {
        SchemaFormat::Turtle | SchemaFormat::NTriples => {
            let triples = turtle::parse_terms(raw).map_err(|e| {
                let name = if format == SchemaFormat::Turtle {
                    "Turtle"
                } else {
                    "N-Triples"
                };
                format!("{name}: {e}")
            })?;
            let name = if format == SchemaFormat::Turtle {
                "Turtle"
            } else {
                "N-Triples"
            };
            let imports = imports_in(&triples, name);
            let (schema, mut w) = turtle::schema_from_triples(triples, name)?;
            w.extend(imports);
            (schema, w)
        }
        SchemaFormat::RdfXml => {
            let (triples, notes) = rdfxml::parse_terms(raw).map_err(|e| format!("RDF/XML: {e}"))?;
            let imports = imports_in(&triples, "RDF/XML");
            let (schema, mut w) = turtle::schema_from_triples(triples, "RDF/XML")?;
            w.extend(imports);
            w.extend(entity_notes(notes, "RDF/XML"));
            (schema, w)
        }
        SchemaFormat::OwlXml | SchemaFormat::OwlFunctional | SchemaFormat::Manchester => {
            let mut notes = Vec::new();
            let (mut axioms, mut unread, name) = match format {
                SchemaFormat::OwlXml => {
                    let (a, n) = owl::parse_owl_xml(raw).map_err(|e| format!("OWL/XML: {e}"))?;
                    notes = n;
                    (a, Vec::new(), "OWL/XML")
                }
                SchemaFormat::OwlFunctional => (
                    owl::parse_functional(raw)
                        .map_err(|e| format!("OWL Functional Syntax: {e}"))?,
                    Vec::new(),
                    "OWL Functional Syntax",
                ),
                _ => {
                    let (a, u) = owl::parse_manchester(raw)
                        .map_err(|e| format!("Manchester OWL Syntax: {e}"))?;
                    (a, u, "Manchester OWL Syntax")
                }
            };
            let imports = take_imports(&mut axioms, name);
            let (triples, mut w) = owl::axioms_to_triples(&axioms, name);
            w.extend(imports);
            w.extend(entity_notes(notes, name));
            let (schema, rdf_w) = turtle::schema_from_triples(triples, name)?;
            // Manchester sections with no axiom form, by kind and count.
            unread.sort();
            let mut kinds: Vec<(String, usize)> = Vec::new();
            for u in unread {
                match kinds.iter_mut().find(|(k, _)| *k == u) {
                    Some((_, n)) => *n += 1,
                    None => kinds.push((u, 1)),
                }
            }
            w.extend(
                kinds
                    .into_iter()
                    .map(|(k, n)| format!("{name} schema: {k} not read ({n})")),
            );
            w.extend(rdf_w);
            (schema, w)
        }
        SchemaFormat::SqlDdl => {
            sql::schema_from_sql_with_warnings(raw).map_err(|e| format!("SQL DDL: {e}"))?
        }
        SchemaFormat::GraphqlSdl => graphql::schema_from_graphql_with_warnings(raw)
            .map_err(|e| format!("GraphQL SDL: {e}"))?,
        SchemaFormat::Prose => prose::schema_from_prose(raw)?,
        // Read from the text itself so classes and nodes keep the file's order.
        SchemaFormat::LinkMl => {
            linkml::schema_from_linkml_text(raw).map_err(|e| format!("LinkML: {e}"))?
        }
        SchemaFormat::Ogs => {
            ogs::schema_from_ogs_text(raw).map_err(|e| format!("Neo4j OGS: {e}"))?
        }
        SchemaFormat::Json
        | SchemaFormat::Yaml
        | SchemaFormat::AomExport
        | SchemaFormat::JsonLd
        | SchemaFormat::JsonSchema => {
            let value: Value = if format == SchemaFormat::Yaml || ext == "yaml" || ext == "yml" {
                serde_yaml::from_str(raw)
                    .map_err(|e| format!("{e} (a schema file is {FORMATS_HELP})"))?
            } else {
                serde_json::from_str(raw)
                    .map_err(|e| format!("{e} (a schema file is {FORMATS_HELP})"))?
            };
            if !value.is_object() && !value.is_array() {
                return Err(format!("not a schema (a schema file is {FORMATS_HELP})"));
            }
            let (schema, w, _) = schema_from_value(&value, format == SchemaFormat::Yaml)?;
            return Ok((
                schema,
                w,
                value_format(&value, format == SchemaFormat::Yaml),
                schema_origin(&value),
            ));
        }
    };
    Ok((schema, warnings, format, SchemaOrigin::default()))
}

/// What a schema document says it was made from: the top-level `derived_from` that
/// Meta Ontology Lean writes beside `ontology_anything_schema` (`tool`, `from.sha256` of
/// the report, `sources[]` with each file's SHA-256). `None` when there is none.
pub fn schema_lineage(v: &Value) -> Option<SchemaLineage> {
    let d = v.get("derived_from")?.as_object()?;
    let lineage = SchemaLineage {
        tool: d
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        report_sha256: d
            .get("from")
            .and_then(|f| f.get("sha256"))
            .and_then(Value::as_str)
            .map(str::to_string),
        sources: d
            .get("sources")
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
    };
    tracing::info!(
        tool = %lineage.tool,
        "meta-ontology schema derived from report sha256={} sources={}",
        lineage.report_sha256.as_deref().unwrap_or("none"),
        lineage.sources
    );
    Some(lineage)
}

/// [`schema_lineage`] and [`schema_not_exported`] of one schema document.
pub fn schema_origin(v: &Value) -> SchemaOrigin {
    SchemaOrigin {
        derived_from: schema_lineage(v),
        not_exported: schema_not_exported(v),
        contradictions: Vec::new(),
        property_rule_added: Vec::new(),
    }
}

/// Meta Ontology Lean rule kinds (`Conversion.ruleKind`) that this engine's schema has a
/// key for, with that key. The export may still leave them out; `docs/integrations.md`
/// keeps the same table for MOL's `oaCarries`.
pub const MOL_CARRIABLE: &[(&str, &str)] = &[
    ("dom", "relation_types[].source"),
    ("rng", "relation_types[].target"),
    ("key", "entity_types[].keys"),
    ("irrefl", "constraints[] kind irreflexive"),
    ("refl", "constraints[] kind reflexive"),
    ("self", "constraints[] kind self"),
    ("selfRev", "constraints[] kind self_rev"),
    ("symm", "constraints[] kind symmetric"),
    ("trans", "constraints[] kind transitive"),
    ("inv", "constraints[] kind inverse_of"),
    ("disjProp", "relation_types[].disjoint_with"),
    ("chain", "constraints[] kind property_chain"),
    ("diffInd", "constraints[] kind different_from"),
    ("sub", "entity_types[].subclass_of"),
    ("disj", "entity_types[].disjoint_with"),
    ("subProp", "relation_types[].subclass_of"),
    ("minCard", "constraints[] kind relation_count params.min"),
    ("maxCard", "constraints[] kind relation_count params.max"),
    ("func", "relation_types[].cardinality many_to_one"),
    ("enum", "properties.<name>.enum_values"),
];

/// Names a `not_exported` list warning shows before `and N more`.
const NOT_EXPORTED_NAMES_SHOWN: usize = 5;

/// The `not_exported` lists, with what each warning calls them.
const NOT_EXPORTED_LISTS: [(&str, &str); 3] = [
    ("written_as_any", "relation types written with `*` ends"),
    (
        "without_relation_type",
        "properties with rules but no relation type",
    ),
    (
        "domain_or_range_only",
        "properties with only a domain or only a range",
    ),
];

/// The top-level `not_exported` block Meta Ontology Lean writes beside
/// `ontology_anything_schema` (MOL-121, `oaNotExported`): rule kinds the export left
/// out with counts, and the relations and properties it could not type. Returned as
/// written, for `meta.schema_not_exported`; `None` when there is none or it states no
/// loss (only `carries`, zero counts, empty lists).
pub fn schema_not_exported(v: &Value) -> Option<Value> {
    let block = v.get("not_exported")?.as_object()?;
    let counted = block
        .get("not_carried")
        .and_then(Value::as_object)
        .is_some_and(|m| m.values().any(|n| n.as_u64().is_some_and(|n| n > 0)));
    let listed = NOT_EXPORTED_LISTS.iter().any(|(k, _)| {
        block
            .get(*k)
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
    });
    (counted || listed).then(|| Value::Object(block.clone()))
}

/// One warning per rule kind in `not_exported.not_carried` (with its count, and the key
/// that could hold it when this schema has one) and one per non-empty name list.
fn not_exported_warnings(v: &Value) -> Vec<String> {
    let Some(block) = schema_not_exported(v) else {
        return Vec::new();
    };
    let block = block
        .as_object()
        .expect("schema_not_exported returns an object");
    for k in block.keys() {
        if k != "carries" && k != "not_carried" && !NOT_EXPORTED_LISTS.iter().any(|(l, _)| l == k) {
            tracing::info!(key = %k, "meta-ontology not_exported: unknown key ignored");
        }
    }
    let mut out = Vec::new();
    if let Some(kinds) = block.get("not_carried").and_then(Value::as_object) {
        for (kind, n) in kinds {
            let Some(n) = n.as_u64() else {
                tracing::info!(kind = %kind, "meta-ontology not_exported: count is not a number, ignored");
                continue;
            };
            if n == 0 {
                continue;
            }
            out.push(match MOL_CARRIABLE.iter().find(|(k, _)| k == kind) {
                Some((_, key)) => format!(
                    "meta-ontology schema: {n} `{kind}` rules not exported; an Ontology Anything schema can hold them as {key}, the export left them out"
                ),
                None => format!(
                    "meta-ontology schema: {n} `{kind}` rules not exported; an Ontology Anything schema has no place for them"
                ),
            });
        }
    }
    for (key, what) in NOT_EXPORTED_LISTS {
        let names: Vec<&str> = block
            .get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if names.is_empty() {
            continue;
        }
        let shown = names[..names.len().min(NOT_EXPORTED_NAMES_SHOWN)].join(", ");
        let rest = names.len().saturating_sub(NOT_EXPORTED_NAMES_SHOWN);
        let more = if rest > 0 {
            format!(" and {rest} more")
        } else {
            String::new()
        };
        out.push(format!(
            "meta-ontology schema: {} {what} not exported ({key}): {shown}{more}",
            names.len()
        ));
    }
    tracing::info!(
        warnings = out.len(),
        "meta-ontology schema states what its export left out"
    );
    out
}

/// One warning per `owl:imports` in `triples`: the imported ontology is never fetched,
/// so what it declares is not in the schema.
fn imports_in(triples: &[turtle::Triple], syntax: &str) -> Vec<String> {
    let imports = format!("{}imports", turtle::OWL);
    let mut out: Vec<String> = Vec::new();
    for (_, p, o) in triples {
        if *p == imports {
            if let turtle::Term::Iri(iri) = o {
                let w = import_warning(syntax, iri);
                if !out.contains(&w) {
                    out.push(w);
                }
            }
        }
    }
    out
}

/// Removes the `Import(<iri>)` axioms of an OWL document and says each one is not fetched.
fn take_imports(axioms: &mut Vec<owl::Node>, syntax: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    axioms.retain(|a| match a {
        owl::Node::App(f, args) if f == "Import" => {
            if let [owl::Node::Iri(iri)] = args.as_slice() {
                let w = import_warning(syntax, iri);
                if !out.contains(&w) {
                    out.push(w);
                }
            }
            false
        }
        _ => true,
    });
    out
}

fn import_warning(syntax: &str, iri: &str) -> String {
    tracing::info!(syntax, iri, "owl:imports not fetched");
    format!("{syntax} schema: owl:imports <{iri}> not fetched")
}

/// The XML reader's notes (an external entity not fetched) as schema warnings.
fn entity_notes(notes: Vec<String>, syntax: &str) -> Vec<String> {
    notes
        .into_iter()
        .map(|n| format!("{syntax} schema: {n}"))
        .collect()
}

/// True when `v` is a `meta-ontology concepts` / `export --to ontology-anything` JSON
/// document: either the combined `concepts.json` (wrapping `ontology_anything_schema`) or
/// the standalone `schema.json` (`entity_types` whose entries use `attributes` or
/// `key_attributes`, or top-level `name` + `version` metadata).
pub fn is_meta_ontology_schema(v: &Value) -> bool {
    let Some(m) = v.as_object() else {
        return false;
    };
    if m.get("ontology_anything_schema")
        .is_some_and(Value::is_object)
    {
        return true;
    }
    let Some(ets) = m.get("entity_types").and_then(Value::as_array) else {
        return false;
    };
    if ets.iter().any(|e| {
        e.get("attributes").is_some_and(Value::is_array) || e.get("key_attributes").is_some()
    }) {
        return true;
    }
    m.get("name").is_some_and(Value::is_string) && m.get("version").is_some_and(Value::is_string)
}

fn entity_ancestors<'a>(entity_types: &'a [EntityTypeDef], ty: &'a str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut cur = Some(ty);
    let mut hops = 0;
    while let Some(t) = cur {
        if out.contains(&t) {
            break;
        }
        out.push(t);
        hops += 1;
        if hops > entity_types.len() {
            break;
        }
        cur = entity_types
            .iter()
            .find(|e| e.name == t)
            .and_then(|e| e.subclass_of.as_deref());
    }
    out
}

fn lowest_common_ancestor(entity_types: &[EntityTypeDef], types: &[String]) -> Option<String> {
    if types.is_empty() {
        return None;
    }
    if types.len() == 1 {
        return Some(types[0].clone());
    }
    let chains: Vec<Vec<&str>> = types
        .iter()
        .map(|t| entity_ancestors(entity_types, t.as_str()))
        .collect();
    chains[0]
        .iter()
        .copied()
        .find(|cand| chains[1..].iter().all(|c| c.contains(cand)))
        .map(str::to_string)
}

/// Relation types of one name (one per source type that states it) merged into one: the
/// ends become the lowest common ancestor of theirs, or `*` with a warning that starts
/// with `source`.
pub(super) fn merge_relations_by_name(
    entity_types: &[EntityTypeDef],
    raw: Vec<RelationTypeDef>,
    warnings: &mut Vec<String>,
    source: &str,
) -> Vec<RelationTypeDef> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, Vec<RelationTypeDef>> =
        std::collections::HashMap::new();
    for rt in raw {
        if !groups.contains_key(&rt.name) {
            order.push(rt.name.clone());
        }
        groups.entry(rt.name.clone()).or_default().push(rt);
    }

    let mut merged = Vec::with_capacity(order.len());
    for name in order {
        let mut group = groups.remove(&name).unwrap_or_default();
        if group.len() == 1 {
            merged.push(group.pop().unwrap());
            continue;
        }
        let mut sources: Vec<String> = Vec::new();
        let mut targets: Vec<String> = Vec::new();
        let mut first = group.remove(0);
        sources.push(first.source.clone());
        targets.push(first.target.clone());

        for other in group {
            if !sources.contains(&other.source) {
                sources.push(other.source);
            }
            if !targets.contains(&other.target) {
                targets.push(other.target);
            }
            if first.description.is_none() {
                first.description = other.description;
            }
            for (k, v) in other.properties {
                first.properties.entry(k).or_insert(v);
            }
            if first.cardinality.is_none() {
                first.cardinality = other.cardinality;
            }
            if first.iri.is_none() && other.iri.is_some() {
                first.iri = other.iri;
                first.iri_source = other.iri_source;
            }
            for sa in other.same_as {
                if !first.same_as.contains(&sa) {
                    first.same_as.push(sa);
                }
            }
            if first.subclass_of.is_none() {
                first.subclass_of = other.subclass_of;
            }
            for d in other.disjoint_with {
                if !first.disjoint_with.contains(&d) {
                    first.disjoint_with.push(d);
                }
            }
        }

        let merge_side = |endpoints: &[String], side: &str, warnings: &mut Vec<String>| -> String {
            if endpoints.len() == 1 {
                return endpoints[0].clone();
            }
            match lowest_common_ancestor(entity_types, endpoints) {
                Some(lca) => lca,
                None => {
                    warnings.push(format!(
                        "{source}: relation '{}' widened {} to '*' from [{}]",
                        name,
                        side,
                        endpoints.join(", ")
                    ));
                    "*".to_string()
                }
            }
        };

        first.source = merge_side(&sources, "source", warnings);
        first.target = merge_side(&targets, "target", warnings);
        merged.push(first);
    }
    merged
}

fn meta_ontology_schema_from_value(v: &Value) -> Result<(OntologySchema, Vec<String>), String> {
    let root = match v.get("ontology_anything_schema") {
        Some(inner) if inner.is_object() => inner,
        _ => v,
    };
    let Some(obj) = root.as_object() else {
        return Err("meta-ontology schema must be a JSON object".into());
    };
    let raw_ets = obj
        .get("entity_types")
        .and_then(Value::as_array)
        .ok_or_else(|| "meta-ontology schema missing `entity_types` array".to_string())?;

    let mut entity_types = Vec::with_capacity(raw_ets.len());
    for (idx, item) in raw_ets.iter().enumerate() {
        let Some(et) = item.as_object() else {
            return Err(format!(
                "meta-ontology entity_types[{idx}] must be an object"
            ));
        };
        let name = et
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("meta-ontology entity_types[{idx}] missing `name`"))?
            .to_string();
        let description = et
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string);
        let iri = et.get("iri").and_then(Value::as_str).map(str::to_string);
        let iri_source = if let Some(src) = et.get("iri_source") {
            serde_json::from_value(src.clone()).ok()
        } else {
            iri.as_ref().map(|_| IriSource::User)
        };
        let mut properties: std::collections::BTreeMap<String, PropertyDef> =
            if let Some(p) = et.get("properties") {
                serde_json::from_value(p.clone())
                    .map_err(|e| format!("meta-ontology entity `{name}` properties: {e}"))?
            } else {
                std::collections::BTreeMap::new()
            };
        let names_in = |field: &str| -> Vec<String> {
            et.get(field)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|k| !k.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        // Meta Ontology Lean reads `key_attributes` where `keys` says nothing.
        let mut keys = names_in("keys");
        if keys.is_empty() {
            keys = names_in("key_attributes");
        }

        if let Some(attrs) = et.get("attributes").and_then(Value::as_array) {
            for (ai, attr) in attrs.iter().enumerate() {
                let Some(am) = attr.as_object() else {
                    return Err(format!(
                        "meta-ontology entity `{name}`.attributes[{ai}] must be an object"
                    ));
                };
                let attr_name = am
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!("meta-ontology entity `{name}`.attributes[{ai}] missing `name`")
                    })?
                    .to_string();
                let prop_type = am
                    .get("data_type")
                    .or_else(|| am.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("string")
                    .to_string();
                let required = am.get("required").and_then(Value::as_bool).unwrap_or(false);
                let attr_desc = am
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let enum_values = am.get("enum_values").and_then(Value::as_array).map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                });
                let unit = am.get("unit").and_then(Value::as_str).map(str::to_string);
                if am.get("is_key").and_then(Value::as_bool) == Some(true)
                    && !keys.contains(&attr_name)
                {
                    keys.push(attr_name.clone());
                }
                properties.insert(
                    attr_name,
                    PropertyDef {
                        prop_type,
                        required,
                        description: attr_desc,
                        enum_values,
                        unit,
                        aliases: Vec::new(),
                    },
                );
            }
        }

        let synonyms: Vec<String> = et
            .get("synonyms")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let same_as: Vec<String> = et
            .get("same_as")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let subclass_of = et
            .get("subclass_of")
            .and_then(Value::as_str)
            .map(str::to_string);
        let disjoint_with: Vec<String> = et
            .get("disjoint_with")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        entity_types.push(EntityTypeDef {
            name,
            description,
            properties,
            keys,
            synonyms,
            iri,
            iri_source,
            same_as,
            subclass_of,
            disjoint_with,
            partition_key: Vec::new(),
            implied_name: false,
            related_synonyms: Vec::new(),
            broad_synonyms: Vec::new(),
            narrow_synonyms: Vec::new(),
            label: None,
        });
    }

    let raw_relation_types: Vec<RelationTypeDef> = match obj.get("relation_types") {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone())
            .map_err(|e| format!("meta-ontology relation_types: {e}"))?,
        _ => Vec::new(),
    };
    let mut warnings = Vec::new();
    let relation_types = merge_relations_by_name(
        &entity_types,
        raw_relation_types,
        &mut warnings,
        "meta-ontology schema",
    );
    warnings.extend(not_exported_warnings(v));
    let constraints: Vec<SchemaConstraint> = match obj.get("constraints") {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone())
            .map_err(|e| format!("meta-ontology constraints: {e}"))?,
        _ => Vec::new(),
    };

    Ok((
        OntologySchema {
            entity_types,
            relation_types,
            constraints,
            saved_queries: Vec::new(),
        },
        warnings,
    ))
}

/// Reads a schema given as a JSON value: this engine's schema, an auto-ontology-mcp
/// export, a meta-ontology export, JSON-LD, a JSON Schema, or a string holding schema
/// text in any format.
pub fn schema_from_value(
    v: &Value,
    yaml: bool,
) -> Result<(OntologySchema, Vec<String>, SchemaFormat), String> {
    if let Value::String(text) = v {
        return schema_from_text(text, "");
    }
    let format = value_format(v, yaml);
    let (schema, warnings) = match format {
        SchemaFormat::JsonLd => {
            let triples = jsonld::parse_terms(v).map_err(|e| format!("JSON-LD: {e}"))?;
            let imports = imports_in(&triples, "JSON-LD");
            let (schema, mut w) = turtle::schema_from_triples(triples, "JSON-LD")?;
            w.extend(imports);
            (schema, w)
        }
        SchemaFormat::AomExport => aom::schema_from_aom_with_warnings(v)
            .map_err(|e| format!("auto-ontology-mcp export: {e}"))?,
        SchemaFormat::JsonSchema => jsonschema::schema_from_json_schema_with_warnings(v)
            .map_err(|e| format!("JSON Schema: {e}"))?,
        SchemaFormat::LinkMl | SchemaFormat::Ogs => {
            let doc = serde_yaml::to_value(v).map_err(|e| e.to_string())?;
            if format == SchemaFormat::LinkMl {
                linkml::schema_from_linkml(&doc).map_err(|e| format!("LinkML: {e}"))?
            } else {
                ogs::schema_from_ogs(&doc).map_err(|e| format!("Neo4j OGS: {e}"))?
            }
        }
        _ if is_meta_ontology_schema(v) => meta_ontology_schema_from_value(v)?,
        _ => {
            let mut v = v.clone();
            super::desugar_inline_rules(&mut v, false)?;
            super::check_schema_keys(&v)?;
            (
                serde_json::from_value(v).map_err(|e| e.to_string())?,
                Vec::new(),
            )
        }
    };
    Ok((schema, warnings, format))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_by_content_before_extension() {
        let rdf = r##"<?xml version="1.0"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"/>"##;
        assert_eq!(detect(rdf, "owl"), SchemaFormat::RdfXml);
        assert_eq!(detect("@prefix : <x#> .", "owl"), SchemaFormat::Turtle);
        assert_eq!(
            detect("<http://a#x> <http://a#y> <http://a#z> .", "txt"),
            SchemaFormat::NTriples
        );
        assert_eq!(
            detect(
                "<Ontology xmlns=\"http://www.w3.org/2002/07/owl#\"/>",
                "xml"
            ),
            SchemaFormat::OwlXml
        );
        assert_eq!(
            detect("Prefix(:=<http://a#>)", ""),
            SchemaFormat::OwlFunctional
        );
        assert_eq!(
            detect("Prefix: : <http://a#>", ""),
            SchemaFormat::Manchester
        );
        assert_eq!(detect("CREATE TABLE t (id INT);", ""), SchemaFormat::SqlDdl);
        assert_eq!(
            detect("type Person { id: ID! name: String }", ""),
            SchemaFormat::GraphqlSdl
        );
        assert_eq!(
            detect(r##"{"$defs": {"A": {"type": "object"}}}"##, ""),
            SchemaFormat::JsonSchema
        );
        assert_eq!(detect(r##"{"@context": {}}"##, ""), SchemaFormat::JsonLd);
        assert_eq!(detect(r##"{"entity_types": []}"##, ""), SchemaFormat::Json);
        assert_eq!(detect("entity_types: []", "yaml"), SchemaFormat::Yaml);
    }

    #[test]
    fn imports_not_fetched_in_any_owl_syntax() {
        let iri = "http://example.org/imported.owl";
        let docs = [
            (
                format!(
                    r##"<?xml version="1.0"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:owl="http://www.w3.org/2002/07/owl#">
  <owl:Ontology rdf:about="http://example.org/o"><owl:imports rdf:resource="{iri}"/></owl:Ontology>
  <owl:Class rdf:about="http://example.org/o#A"/>
</rdf:RDF>"##
                ),
                "owl",
                SchemaFormat::RdfXml,
            ),
            (
                format!(
                    r##"<?xml version="1.0"?>
<Ontology xmlns="http://www.w3.org/2002/07/owl#" ontologyIRI="http://example.org/o">
  <Import>{iri}</Import>
  <Declaration><Class IRI="http://example.org/o#A"/></Declaration>
</Ontology>"##
                ),
                "owx",
                SchemaFormat::OwlXml,
            ),
            (
                format!(
                    "@prefix owl: <http://www.w3.org/2002/07/owl#> .\n<http://example.org/o> a owl:Ontology ; owl:imports <{iri}> .\n<http://example.org/o#A> a owl:Class .\n"
                ),
                "ttl",
                SchemaFormat::Turtle,
            ),
            (
                format!(
                    "Prefix(:=<http://example.org/o#>)\nOntology(<http://example.org/o>\n  Import(<{iri}>)\n  Declaration(Class(:A))\n)\n"
                ),
                "ofn",
                SchemaFormat::OwlFunctional,
            ),
            (
                format!("Prefix: : <http://example.org/o#>\nOntology: <http://example.org/o>\nImport: <{iri}>\nClass: A\n"),
                "omn",
                SchemaFormat::Manchester,
            ),
        ];
        for (doc, ext, want) in docs {
            let (schema, w, format) = schema_from_text(&doc, ext).unwrap();
            assert_eq!(format, want);
            assert!(
                schema.entity_types.iter().any(|e| e.name == "A"),
                "{want:?}"
            );
            let named: Vec<&String> = w
                .iter()
                .filter(|w| w.contains(&format!("owl:imports <{iri}> not fetched")))
                .collect();
            assert_eq!(named.len(), 1, "{want:?}: {w:?}");
            assert!(!w.iter().any(|w| w.contains("Import not read")), "{w:?}");
        }
    }

    #[test]
    fn external_entity_in_schema_is_a_warning_and_bomb_an_error() {
        let rdf = r##"<?xml version="1.0"?>
<!DOCTYPE rdf:RDF [ <!ENTITY ext SYSTEM "file:///etc/passwd"> ]>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:owl="http://www.w3.org/2002/07/owl#">
  <owl:Class rdf:about="http://example.org/o#A"/>
</rdf:RDF>"##;
        let (_, w, _) = schema_from_text(rdf, "owl").unwrap();
        assert!(
            w.iter()
                .any(|w| w == "RDF/XML schema: external XML entity 'ext' not fetched"),
            "{w:?}"
        );
        let owx = rdf
            .replace(
                "rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:owl",
                "Ontology xmlns",
            )
            .replace("</rdf:RDF>", "</Ontology>")
            .replace(
                "<owl:Class rdf:about=\"http://example.org/o#A\"/>",
                "<Declaration><Class IRI=\"http://example.org/o#A\"/></Declaration>",
            );
        let (_, w, f) = schema_from_text(&owx, "owx").unwrap();
        assert_eq!(f, SchemaFormat::OwlXml);
        assert!(
            w.iter()
                .any(|w| w.contains("external XML entity 'ext' not fetched")),
            "{w:?}"
        );

        let mut bomb =
            String::from("<?xml version=\"1.0\"?>\n<!DOCTYPE rdf:RDF [<!ENTITY l0 \"lol\">");
        for k in 1..=9 {
            bomb.push_str(&format!(
                "<!ENTITY l{k} \"{}\">",
                format!("&l{};", k - 1).repeat(10)
            ));
        }
        bomb.push_str("]>\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"x\">&l9;</rdf:Description></rdf:RDF>");
        let e = schema_from_text(&bomb, "rdf").err().unwrap();
        assert!(
            e.starts_with("RDF/XML: XML entity expansion exceeds 16777216"),
            "{e}"
        );
    }

    #[test]
    fn manchester_documents_starting_with_any_axiom_frame_are_detected() {
        for frame in [
            "DisjointProperties: :p, :q",
            "EquivalentProperties: :p, :q",
            "SameIndividual: :a, :b",
            "DifferentIndividuals: :a, :b",
            "DisjointClasses: :A, :B",
        ] {
            assert_eq!(detect(frame, ""), SchemaFormat::Manchester, "{frame}");
        }
    }
}
