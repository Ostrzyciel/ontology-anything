use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

use crate::error::{EngineError, Result};

pub mod aom;
pub mod contradictions;
pub mod doc_tables;
pub mod graphql;
pub mod inline;
pub mod jsonld;
pub mod jsonschema;
pub mod linkml;
pub mod list_cells;
pub mod load;
pub mod ogs;
pub mod owl;
pub mod property_rules;
pub mod prose;
pub mod rdfxml;
pub mod shacl;
pub mod sql;
pub mod table_induce;
pub mod table_rows;
pub mod tree_induce;
pub mod turtle;
pub mod units;
pub mod vocab;
pub(crate) mod xml;

pub use inline::desugar_inline_rules;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SchemaMode {
    Strict,
    #[default]
    Hybrid,
    Auto,
}

impl SchemaMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            SchemaMode::Strict => "strict",
            SchemaMode::Hybrid => "hybrid",
            SchemaMode::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    #[default]
    PropertyGraph,
    JsonLd,
    AutoOntologyMcp,
    /// RDF 1.1 Turtle.
    Turtle,
    /// `neo4j-admin database import` CSV: a nodes file and a relationships file.
    #[serde(rename = "neo4j_csv")]
    Neo4jCsv,
    /// GraphML XML (yEd, Gephi, NetworkX, Cytoscape).
    #[serde(rename = "graphml")]
    GraphMl,
    /// Mermaid flowchart (`graph LR`), renders on GitHub and in Markdown viewers.
    Mermaid,
}

impl OutputFormat {
    pub const ALL: [OutputFormat; 7] = [
        OutputFormat::PropertyGraph,
        OutputFormat::JsonLd,
        OutputFormat::AutoOntologyMcp,
        OutputFormat::Turtle,
        OutputFormat::Neo4jCsv,
        OutputFormat::GraphMl,
        OutputFormat::Mermaid,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            OutputFormat::PropertyGraph => "property_graph",
            OutputFormat::JsonLd => "json_ld",
            OutputFormat::AutoOntologyMcp => "auto_ontology_mcp",
            OutputFormat::Turtle => "turtle",
            OutputFormat::Neo4jCsv => "neo4j_csv",
            OutputFormat::GraphMl => "graphml",
            OutputFormat::Mermaid => "mermaid",
        }
    }

    /// True for formats that are not a JSON document. The engine wraps them in a JSON
    /// envelope (`{"format", "media_type", "meta", "content" | "files"}`) so caching,
    /// jobs and gRPC keep one transport; the CLI and the HTTP sync endpoint unwrap it.
    pub fn is_text(&self) -> bool {
        matches!(
            self,
            OutputFormat::Turtle
                | OutputFormat::Neo4jCsv
                | OutputFormat::GraphMl
                | OutputFormat::Mermaid
        )
    }

    /// MIME type of the format's content (each file's, for `neo4j_csv`).
    pub fn media_type(&self) -> &'static str {
        match self {
            OutputFormat::PropertyGraph | OutputFormat::AutoOntologyMcp => "application/json",
            OutputFormat::JsonLd => "application/ld+json",
            OutputFormat::Turtle => "text/turtle",
            OutputFormat::Neo4jCsv => "text/csv",
            OutputFormat::GraphMl => "application/graphml+xml",
            OutputFormat::Mermaid => "text/vnd.mermaid",
        }
    }
}

/// An entity the caller already knows (from its own store, e.g. auto-ontology-mcp):
/// an extracted entity of the same type whose name or alias matches after
/// normalization (Unicode NFKC, case, whitespace, punctuation) is output under this
/// name, with these key values and the id they derive, so every document gives it the
/// same id and the same upsert key. Nothing is kept between requests.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct KnownEntity {
    #[serde(rename = "type", alias = "entity_type")]
    pub entity_type: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Source-ontology member class names (exported by `meta-ontology concepts`),
    /// accepted alongside `entity_type` when matching extracted entities.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub member_types: Vec<String>,
    /// Key property values (`{"ticker": "ACME"}`), also accepted as `key` or
    /// `properties`. Set on the matched entity; they also drive its id.
    #[serde(
        default,
        alias = "key",
        alias = "properties",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub keys: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    /// `superseded` or `retracted` for an item of auto-ontology-mcp's `retired_entities`
    /// (AOM-231): an old version of a stored record, never matched as a current entity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<crate::ir::FactStatus>,
    /// The current record that replaced a retired item. When its name differs, the
    /// retired name becomes an alias of that record's known entity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<KnownSuccessor>,
    /// Why the store retracted the record (retired items only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retracted_reason: Option<String>,
    /// When the retired version stopped holding (retired items only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<String>,
}

/// The record a retired known entity was superseded by: `{name, keys}`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct KnownSuccessor {
    pub name: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<String, Value>,
}

impl KnownEntity {
    /// A current entity, not a retired version from `retired_entities`.
    pub fn is_current(&self) -> bool {
        self.status.is_none()
    }
}

/// auto-ontology-mcp's `retired_entities` as [`KnownEntity`] items that keep their status.
/// An item without a retired status counts as `superseded`: it is listed as retired.
fn retired_known_entities(v: Value) -> std::result::Result<Vec<KnownEntity>, String> {
    let Value::Array(items) = v else {
        return match v {
            Value::Null => Ok(Vec::new()),
            _ => Err("known entities: `retired_entities` must be a list".into()),
        };
    };
    items
        .into_iter()
        .enumerate()
        .map(|(i, mut item)| {
            if let Some(m) = item.as_object_mut() {
                let retired = matches!(
                    m.get("status").and_then(Value::as_str),
                    Some("superseded" | "retracted")
                );
                if !retired {
                    m.insert("status".into(), json!("superseded"));
                }
            }
            serde_json::from_value(item)
                .map_err(|e| format!("known entities: retired_entities[{i}]: {e}"))
        })
        .collect()
}

/// Extracts a known-entities list from a parsed JSON/YAML value: a list of [`KnownEntity`],
/// an object holding it under `known_entities` or `entities`, or an `export_ontology`
/// tool reply (`{"format": "json"|"yaml", "document": "..."}`) whose `document` holds one.
/// An export's `retired_entities` come after the current items with their `status` set.
pub fn known_entities_from_value(v: Value) -> std::result::Result<Vec<KnownEntity>, String> {
    let list = match v {
        Value::Null => return Ok(Vec::new()),
        Value::Object(mut m) => {
            if m.get("format").and_then(Value::as_str) == Some(aom::EXPORT_FORMAT) {
                let problems = aom::export_problems(&Value::Object(m.clone()));
                // Only the lists this reader takes stop it; the rest is the schema's business.
                let (mine, rest): (Vec<String>, Vec<String>) =
                    problems.into_iter().partition(|p| {
                        p.starts_with("known_entities") || p.starts_with("retired_entities")
                    });
                for p in &rest {
                    tracing::warn!(problem = %p, "known entities: export_ontology.v1 problem outside the known entities");
                }
                if !mine.is_empty() {
                    tracing::warn!(
                        problems = mine.len(),
                        "known entities: export_ontology.v1 document rejected"
                    );
                    return Err(format!(
                        "known entities: does not match export_ontology.v1: {}",
                        mine.join("; ")
                    ));
                }
                tracing::debug!("known entities: export_ontology.v1 lists checked");
            }
            if let Some(inner) = m.remove("known_entities") {
                if inner.is_object() {
                    return known_entities_from_value(inner);
                }
                // Retired rows of an auto-ontology-mcp export (AOM-231) follow the current
                // ones and keep their status.
                if let Some(retired) = m.remove("retired_entities") {
                    let mut out = known_entities_from_value(inner)?;
                    out.extend(retired_known_entities(retired)?);
                    return Ok(out);
                }
                inner
            } else if let Some(list) = m.remove("entities") {
                list
            } else if let Some(doc) = m.get("document").and_then(Value::as_str) {
                let inner: Value = match m.get("format").and_then(Value::as_str) {
                    Some("yaml") | Some("yml") => serde_yaml::from_str(doc)
                        .or_else(|_| serde_json::from_str(doc))
                        .map_err(|e| format!("known entities: invalid wrapped document: {e}"))?,
                    _ => serde_json::from_str(doc)
                        .or_else(|_| serde_yaml::from_str(doc))
                        .map_err(|e| format!("known entities: invalid wrapped document: {e}"))?,
                };
                return known_entities_from_value(inner);
            } else {
                return Err(
                    "known entities: expected a list, or an object with `known_entities`".into(),
                );
            }
        }
        other => other,
    };
    let out: Vec<KnownEntity> =
        serde_json::from_value(list).map_err(|e| format!("known entities: {e}"))?;
    for (i, k) in out.iter().enumerate() {
        if k.entity_type.trim().is_empty() || k.name.trim().is_empty() {
            return Err(format!(
                "known entities: item {} needs a non-empty `type` and `name`",
                i + 1
            ));
        }
    }
    Ok(out)
}

/// Reads a known-entities list from JSON or YAML text: a list of [`KnownEntity`], an
/// object holding it under `known_entities` or `entities`, or an `export_ontology`
/// tool reply wrapping a JSON or YAML document.
pub fn parse_known_entities(raw: &str) -> std::result::Result<Vec<KnownEntity>, String> {
    let t = raw.trim();
    let v: Value = match serde_json::from_str(t) {
        Ok(v) => v,
        Err(e) if t.starts_with('[') || t.starts_with('{') => {
            return Err(format!("invalid known entities JSON: {e}"))
        }
        Err(_) => {
            serde_yaml::from_str(t).map_err(|e| format!("invalid known entities YAML: {e}"))?
        }
    };
    known_entities_from_value(v)
}

fn deserialize_known_entities_any<'de, D>(d: D) -> std::result::Result<Vec<KnownEntity>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = Option::<Value>::deserialize(d)?;
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(v) => known_entities_from_value(v).map_err(serde::de::Error::custom),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    Fast,
    Economical,
    #[default]
    Balanced,
    Verified,
}

impl ExecutionMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ExecutionMode::Fast => "fast",
            ExecutionMode::Economical => "economical",
            ExecutionMode::Balanced => "balanced",
            ExecutionMode::Verified => "verified",
        }
    }
}

/// Evidence & logic verification depth from unchecked (`L0`) through logical/schema
/// consistency (`L4`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "UPPERCASE")]
pub enum VerificationLevel {
    /// Unchecked pass-through.
    L0,
    /// Citation match: quote and entity spans exist in the source.
    #[default]
    L1,
    /// Semantic support: negation, modality/hedging, direction reversal, and same-type
    /// relation disambiguation.
    L2,
    /// Independent source / cross-span corroboration.
    L3,
    /// Logical and schema verification (disjointness, cardinality, temporal overlap,
    /// inverse consistency, functional constraints).
    L4,
}

impl VerificationLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            VerificationLevel::L0 => "L0",
            VerificationLevel::L1 => "L1",
            VerificationLevel::L2 => "L2",
            VerificationLevel::L3 => "L3",
            VerificationLevel::L4 => "L4",
        }
    }
}

/// Policy applied when a verification check detects a conflict or failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VerificationPolicy {
    /// Keep the fact in emitted output and attach a warning diagnostic.
    Warn,
    /// Exclude the fact from emitted storage output and move it into `held`.
    #[default]
    Hold,
    /// Exclude the fact from emitted storage output and record a hard rejection.
    Reject,
}

impl VerificationPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            VerificationPolicy::Warn => "warn",
            VerificationPolicy::Hold => "hold",
            VerificationPolicy::Reject => "reject",
        }
    }
}

/// Conflict policy for `auto_ontology_mcp` `add_records` batches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AomOnConflict {
    /// Update existing matching rows with incoming values.
    #[default]
    Update,
    /// Keep existing matching rows untouched.
    Skip,
    /// Fail ingestion when a row conflicts with an existing record.
    Error,
    /// Preserve both values as a conflict and mark the record disputed.
    Flag,
}

impl AomOnConflict {
    pub fn as_str(&self) -> &'static str {
        match self {
            AomOnConflict::Update => "update",
            AomOnConflict::Skip => "skip",
            AomOnConflict::Error => "error",
            AomOnConflict::Flag => "flag",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderOptions {
    pub name: Option<String>,
    pub model: Option<String>,
}

/// Unknown keys are rejected, so a misspelled option (`schema` instead of `ontology_schema`)
/// fails with a 400 instead of being silently ignored.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtractionOptions {
    pub schema_mode: SchemaMode,
    pub output_format: OutputFormat,
    /// Registered strategy name. Left out of a request, the server's default is used
    /// (`grounded_v17`, or `[pipeline] default_strategy` from the config).
    #[serde(default)]
    pub extraction_strategy: String,
    pub provider: Option<ProviderOptions>,
    /// The schema, or a schema exported from auto-ontology-mcp (see [`aom`]).
    #[serde(deserialize_with = "deserialize_schema_any")]
    pub ontology_schema: Option<OntologySchema>,
    pub source_title: Option<String>,
    pub source_author: Option<String>,
    /// Canonical URI or URL of the source (used by auto_ontology_mcp for revision deduplication).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_uri: Option<String>,
    /// Pins the benchmark backbone (`google/gemini-3-flash-preview` + `typesafe/jev-1.14`)
    /// and the benchmark-tuned regimes for reproducible runs. Off by default, so the
    /// requested `provider.model` and the configured models are used.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pin_models: bool,
    /// Namespace for entity and vocabulary IRIs in JSON-LD output
    /// (default `urn:ontology-anything:`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_iri: Option<String>,
    /// Entities the caller already knows; see [`KnownEntity`]. Applied after any strategy.
    #[serde(
        default,
        deserialize_with = "deserialize_known_entities_any",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub known_entities: Vec<KnownEntity>,
    /// Evidence verifier: `exact` (default), `fuzzy`, `off`, or a registered plugin's
    /// name. Empty means `exact`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verifier: String,
    /// Caller-supplied source metadata (`kind`, `author`, `trust`...), attached unchanged
    /// to the source in every output format. Never used to weigh or filter facts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub source_tags: BTreeMap<String, String>,
    /// What the schema file said that the schema cannot hold (OWL rules the reader
    /// skips), added to `meta.warnings` of the result.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schema_warnings: Vec<String>,
    /// Where the schema says it came from (its `derived_from`), copied to
    /// `meta.schema_derived_from`. Read from the schema, never from a request key.
    #[serde(skip)]
    pub schema_derived_from: Option<SchemaLineage>,
    /// What the schema's export says it left out (its `not_exported`), copied to
    /// `meta.schema_not_exported`. Read from the schema, never from a request key.
    #[serde(skip)]
    pub schema_not_exported: Option<Value>,
    /// Types and properties of the schema no data can fill ([`contradictions::find`]),
    /// copied to `meta.schema_contradictions`. Read from the schema, never from a request
    /// key.
    #[serde(skip)]
    pub schema_contradictions: Vec<contradictions::SchemaContradiction>,
    /// Property `same_as` pairs that add a rule or leave no possible pair
    /// ([`property_rules::find`]), copied to `meta.property_rule_added`. Read from the
    /// schema, never from a request key.
    #[serde(skip)]
    pub property_rule_added: Vec<property_rules::PropertyRuleAdded>,
    /// Strict mode only: read the input a second time with every relation type's
    /// `source` and `target` hidden (`*`), and hold each relation that read states in the
    /// direction opposite to the schema as `schema_violation`, so a schema with swapped
    /// ends leaves evidence even when the first read bent facts to fit it. Costs the
    /// strategy's calls once more; off by default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check_direction: bool,
    /// Execution mode controlling rule/model/verification routing (`fast`, `economical`,
    /// `balanced`, `verified`). `None` preserves default strategy behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<ExecutionMode>,
    /// Evidence and logic verification level (`L0`..`L4`). `None` preserves default behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_level: Option<VerificationLevel>,
    /// Policy for verification failures and conflicts (`warn`, `hold`, `reject`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_policy: Option<VerificationPolicy>,
    /// Optional prompt version tag for reproducible replay (`"v1"` = single-pass schema-driven
    /// extraction matching the schema-robustness cassettes; `"v2"` = relation-review pass).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_version: Option<String>,
    /// Conflict policy emitted on `auto_ontology_mcp` `records[]` batches
    /// (`update`, `skip`, `error`, `flag`). `None` defaults to `update`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<AomOnConflict>,
    /// Whether `auto_ontology_mcp` `records[]` batches auto-create missing referenced rows
    /// (`create_missing_refs`). `None` defaults to `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_missing_refs: Option<bool>,
    /// Adds `meta.loss_report` to the response: how many source locations, evidence
    /// quotes, temporal qualifiers and `subclass_of` links of the facts the chosen output
    /// format kept (`kept` of `total`), and what it lost. Off by default; it changes
    /// neither the cached result nor its cache key.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub loss_report: bool,
    /// `property_graph` only: leave out every entity and relation with a `status`
    /// (`superseded` or `retracted`) and every relation with an end left out, so a
    /// closed-world reader that ignores `status` sees only the facts that hold now. The
    /// counts go to `meta.warnings`. Off by default; other formats keep their history.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub current_only: bool,
    /// Leave every position out of what pictures, audio and video say about themselves:
    /// no GPS coordinates, no `Place`, no `CAPTURED_AT`, no `©xyz`, in any output format.
    /// A photo's GPS tag can give away a home address. Off by default; when a result does
    /// carry positions, `meta.warnings` says how many files did (never the values).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_location: bool,
    /// Refuse a file cut short (a download that stopped, an attachment trimmed to a size
    /// limit) with an error naming the cause, instead of reading the complete records
    /// before the cut with a `meta.warnings` line. Off by default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reject_damaged: bool,
    /// Send a table or a nested document (CSV, TSV, spreadsheets, JSON arrays, nested
    /// JSON, YAML, TOML, XML) to the model. Off by default: such input is read without a
    /// model, with or without a schema and whatever the provider, in a few milliseconds
    /// with line, cell, JSON Pointer and XML path sources.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_tables_with_model: bool,
    /// The user's Obsidian vault folder. A Markdown note named by its path in the vault
    /// (`filename` relative to the vault, or an absolute path inside it) gets that path
    /// as `source.original` and `source.kind: note` in `auto_ontology_mcp`, so
    /// auto-ontology-mcp's `index_vault` sees it as already modeled. Nothing on disk is
    /// read from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_root: Option<String>,
    /// Read every text input with this encoding (a WHATWG label such as `windows-1251`,
    /// `shift_jis`, `gbk`, or a code page name such as `cp949`), whatever its bytes or
    /// declarations say. Left out, the encoding is taken from a BOM, a declared charset
    /// or detection. The result names it in `meta.source_encoding`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    /// Where the input sits in a vault, as the CLI found it on disk (`--vault-root`,
    /// `AUTO_ONTOLOGY_VAULT`, a folder of notes). Never read from a request.
    #[serde(skip)]
    pub vault: Option<std::sync::Arc<crate::config::VaultContext>>,
    /// Type a given entity list (`{"entities":[{key, name, description}]}`, a JSON
    /// array or JSON Lines of those objects) into the schema's classes instead of
    /// extracting facts: one entity per (key, class), keyed by `key` (see
    /// [`crate::pipeline::entity_typing`]). Needs `ontology_schema`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_typing: Option<EntityTypingOptions>,
    /// When set, [`crate::api`] stores the prepared IR here and skips the result
    /// cache. `--merge` uses that IR to put passages back after the property-graph
    /// round trip, which does not write them. Never read from a request.
    #[serde(skip)]
    pub ir_out: Option<std::sync::Arc<std::sync::Mutex<Option<crate::ir::OntologyIR>>>>,
}

/// Options of the entity-typing path.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityTypingOptions {
    /// Things per model request; `None` or 0 means 45, as Meta Ontology Lean's
    /// `bench/realdata/assign.py` sends them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_size: Option<usize>,
}

impl Default for ExtractionOptions {
    fn default() -> Self {
        Self {
            schema_mode: SchemaMode::Auto,
            output_format: OutputFormat::PropertyGraph,
            extraction_strategy: crate::pipeline::DEFAULT_STRATEGY.to_string(),
            provider: None,
            ontology_schema: None,
            source_title: None,
            source_author: None,
            source_uri: None,
            pin_models: false,
            base_iri: None,
            known_entities: Vec::new(),
            verifier: String::new(),
            source_tags: BTreeMap::new(),
            schema_warnings: Vec::new(),
            schema_derived_from: None,
            schema_not_exported: None,
            schema_contradictions: Vec::new(),
            property_rule_added: Vec::new(),
            check_direction: false,
            execution_mode: None,
            verification_level: None,
            verification_policy: None,
            prompt_version: None,
            on_conflict: None,
            create_missing_refs: None,
            loss_report: false,
            current_only: false,
            no_location: false,
            reject_damaged: false,
            read_tables_with_model: false,
            vault_root: None,
            encoding: None,
            vault: None,
            entity_typing: None,
            ir_out: None,
        }
    }
}

/// JSON with every object's keys sorted, so equal values write equal text whatever
/// order a map (a `HashMap`, an insertion-ordered `Map`) kept them in.
fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                write_canonical(&map[k], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// `ontology_schema` accepts our schema or an auto-ontology-mcp export.
fn deserialize_schema_any<'de, D>(d: D) -> std::result::Result<Option<OntologySchema>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = Option::<Value>::deserialize(d)?;
    match v {
        None | Some(Value::Null) => Ok(None),
        // Schema text in any format, JSON-LD, a JSON Schema, a meta-ontology export, or an
        // auto-ontology-mcp export: read by the same loader as `--schema`.
        Some(v)
            if v.is_string()
                || load::value_format(&v, false) != load::SchemaFormat::Json
                || load::is_meta_ontology_schema(&v) =>
        {
            load::schema_from_value(&v, false)
                .map(|(s, _, f)| {
                    tracing::info!(
                        format = f.as_str(),
                        entity_types = s.entity_types.len(),
                        "request schema read"
                    );
                    Some(s)
                })
                .map_err(serde::de::Error::custom)
        }
        Some(mut v) => {
            desugar_inline_rules(&mut v, false).map_err(serde::de::Error::custom)?;
            serde_json::from_value(v)
                .map(Some)
                .map_err(serde::de::Error::custom)
        }
    }
}

impl ExtractionOptions {
    /// Digest of every option that can change a result, for the result cache key: the
    /// options serialized with their object keys sorted, so a new field is keyed without
    /// anyone listing it. Left out on purpose, each keyed elsewhere or never in a result:
    /// `ontology_schema` (its canonical hash is keyed), `provider`, `extraction_strategy`
    /// and `verifier` (the resolved provider, model, strategy and verifier are keyed),
    /// `loss_report` (kept beside the result under its own key) and `vault` (its digest
    /// is keyed). `schema_derived_from`, `schema_not_exported`, `schema_contradictions`
    /// and `property_rule_added` are not serialized, so they are added here.
    pub fn cache_digest(&self) -> String {
        // Exhaustive on purpose: a new field fails to compile here until it is placed.
        let Self {
            schema_mode: _,
            output_format: _,
            extraction_strategy: _,
            provider: _,
            ontology_schema: _,
            source_title: _,
            source_author: _,
            source_uri: _,
            pin_models: _,
            base_iri: _,
            known_entities: _,
            verifier: _,
            source_tags: _,
            schema_warnings: _,
            schema_derived_from,
            schema_not_exported,
            schema_contradictions,
            property_rule_added,
            check_direction: _,
            execution_mode: _,
            verification_level: _,
            verification_policy: _,
            prompt_version: _,
            on_conflict: _,
            create_missing_refs: _,
            loss_report: _,
            current_only: _,
            no_location: _,
            reject_damaged: _,
            read_tables_with_model: _,
            vault_root: _,
            encoding: _,
            vault: _,
            entity_typing: _,
            ir_out: _,
        } = self;
        const KEYED_ELSEWHERE: [&str; 5] = [
            "ontology_schema",
            "provider",
            "extraction_strategy",
            "verifier",
            "loss_report",
        ];
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Value::Object(map) = &mut v {
            for k in KEYED_ELSEWHERE {
                map.remove(k);
            }
            if let Some(d) = schema_derived_from {
                map.insert(
                    "schema_derived_from".into(),
                    serde_json::to_value(d).unwrap_or_else(|_| Value::String(format!("{d:?}"))),
                );
            }
            if let Some(n) = schema_not_exported {
                map.insert("schema_not_exported".into(), n.clone());
            }
            if !schema_contradictions.is_empty() {
                map.insert("schema_contradictions".into(), json!(schema_contradictions));
            }
            if !property_rule_added.is_empty() {
                map.insert("property_rule_added".into(), json!(property_rule_added));
            }
        }
        let mut out = String::new();
        write_canonical(&v, &mut out);
        blake3::hash(out.as_bytes()).to_hex().to_string()
    }

    /// The encoding `encoding` names; an unknown label is a bad request.
    pub fn forced_encoding(&self) -> Result<Option<&'static oa_charset::Encoding>> {
        let Some(l) = self.encoding.as_deref().filter(|l| !l.trim().is_empty()) else {
            return Ok(None);
        };
        oa_charset::label(l)
            .map(Some)
            .ok_or_else(|| EngineError::BadRequest(unknown_encoding(l)))
    }

    /// Defaults for an API request: no strategy named, so the engine's default is used.
    pub fn for_request() -> Self {
        Self {
            extraction_strategy: String::new(),
            ..Self::default()
        }
    }

    /// Parses the `options` field of an API request (JSON, or YAML). Empty means
    /// [`Self::for_request`]. JSON input reports the JSON error rather than the YAML fallback's.
    pub fn parse(raw: &str) -> std::result::Result<Self, String> {
        let t = raw.trim();
        if t.is_empty() {
            return Ok(Self::for_request());
        }
        let parsed: std::result::Result<Self, String> = match serde_json::from_str(t) {
            Ok(o) => Ok(o),
            Err(e) if t.starts_with('{') => Err(format!("invalid options JSON: {e}")),
            Err(_) => {
                serde_yaml::from_str(t).map_err(|e| format!("invalid options JSON/YAML: {e}"))
            }
        };
        // Name the misspelled schema key and the closest known one.
        let parsed = parsed.map_err(|e| {
            let raw: Option<Value> = serde_json::from_str(t)
                .ok()
                .or_else(|| serde_yaml::from_str(t).ok());
            match raw
                .as_ref()
                .and_then(|r| r.get("ontology_schema"))
                .map(|s| {
                    let mut s = s.clone();
                    desugar_inline_rules(&mut s, false)?;
                    check_schema_keys(&s)
                }) {
                Some(Err(keys)) => format!("invalid ontology_schema: {keys}"),
                _ => e,
            }
        })?;
        let mut parsed = parsed;
        if let Some(s) = parsed.ontology_schema.as_mut() {
            // Before subtypes copy inherited rules: a rule is named where it is written.
            let found = contradictions::find(s);
            let rules = property_rules::find(s);
            s.expand_inheritance();
            parsed.schema_warnings.extend(s.relation_rule_warnings());
            parsed.schema_warnings.extend(found.warnings);
            parsed.schema_warnings.extend(rules.warnings);
            parsed.schema_contradictions = found.items;
            parsed.property_rule_added = rules.items;
            parsed.schema_warnings.extend(s.unit_warnings());
            // Say what the schema (an export, an OWL file, SQL DDL...) held that it did not read.
            let raw: Option<Value> = serde_json::from_str(t)
                .ok()
                .or_else(|| serde_yaml::from_str(t).ok());
            if let Some(v) = raw.as_ref().and_then(|r| r.get("ontology_schema")) {
                let origin = match v {
                    Value::String(t)
                        if t.contains("\"derived_from\"") || t.contains("\"not_exported\"") =>
                    {
                        serde_json::from_str::<Value>(t)
                            .map(|v| load::schema_origin(&v))
                            .unwrap_or_default()
                    }
                    Value::String(_) => SchemaOrigin::default(),
                    v => load::schema_origin(v),
                };
                parsed.schema_derived_from = origin.derived_from;
                parsed.schema_not_exported = origin.not_exported;
                if let Ok((_, w, _)) = load::schema_from_value(v, false) {
                    for w in w {
                        if !parsed.schema_warnings.contains(&w) {
                            parsed.schema_warnings.push(w);
                        }
                    }
                }
            }
        }
        Ok(parsed)
    }

    pub fn validate(&self) -> Result<()> {
        self.forced_encoding()?;
        if let Some(i) = self
            .known_entities
            .iter()
            .position(|k| k.entity_type.trim().is_empty() || k.name.trim().is_empty())
        {
            return Err(EngineError::BadRequest(format!(
                "known_entities[{i}] needs a non-empty `type` and `name`"
            )));
        }
        if self.entity_typing.is_some() && self.ontology_schema.is_none() {
            return Err(EngineError::BadRequest(
                "entity_typing needs ontology_schema: the classes to type into".into(),
            ));
        }
        match self.schema_mode {
            SchemaMode::Strict | SchemaMode::Hybrid => {
                let schema = self.ontology_schema.as_ref().ok_or_else(|| {
                    EngineError::InvalidSchema(format!(
                        "ontology_schema is required when schema_mode is '{}'",
                        self.schema_mode.as_str()
                    ))
                })?;
                schema.validate()?;
            }
            SchemaMode::Auto => {
                if let Some(ref schema) = self.ontology_schema {
                    schema.validate()?;
                }
            }
        }
        Ok(())
    }
}

/// The error for an encoding label nobody knows, with labels that work.
pub fn unknown_encoding(label: &str) -> String {
    format!(
        "unknown encoding '{label}': use a WHATWG label or code page name such as windows-1251, koi8-r, shift_jis, euc-jp, gbk, big5, cp949, windows-1250, iso-8859-1 or tis-620"
    )
}

/// What a schema file says it was made from: Meta Ontology Lean writes `derived_from`
/// at the top level of `concepts` and `export --to ontology-anything` outputs. Written
/// to `meta.schema_derived_from` of a result, only when the schema had it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SchemaLineage {
    /// The tool and version that wrote the schema (`meta-ontology 0.1.0`).
    pub tool: String,
    /// SHA-256 of the report the schema was built from, when the tool names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_sha256: Option<String>,
    /// How many source files the tool fingerprinted.
    pub sources: usize,
}

/// What a schema document says about where it came from and what it lost on the way:
/// Meta Ontology Lean's `derived_from` and `not_exported` blocks, each `None` when the
/// document does not have it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SchemaOrigin {
    pub derived_from: Option<SchemaLineage>,
    /// The `not_exported` block as written (`not_carried` counts by rule kind,
    /// `written_as_any`, `without_relation_type`, `domain_or_range_only`), for
    /// `meta.schema_not_exported`. Only when it states a loss.
    pub not_exported: Option<Value>,
    /// What of the schema no data can fill, for `meta.schema_contradictions`. Filled by
    /// [`crate::cli::load_schema_with_lineage`].
    pub contradictions: Vec<contradictions::SchemaContradiction>,
    /// Property `same_as` pairs that add a rule or leave no possible pair, for
    /// `meta.property_rule_added`. Filled by [`crate::cli::load_schema_with_lineage`].
    pub property_rule_added: Vec<property_rules::PropertyRuleAdded>,
}

/// Unknown keys are rejected (`cardinalty` would silently turn a constraint off);
/// [`check_schema_keys`] names the closest known key.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OntologySchema {
    #[serde(default)]
    pub entity_types: Vec<EntityTypeDef>,
    #[serde(default)]
    pub relation_types: Vec<RelationTypeDef>,
    #[serde(default)]
    pub constraints: Vec<SchemaConstraint>,
    /// Saved SQL queries an auto-ontology-mcp export holds (its `example_queries` with
    /// `sql`, and the `kind: "query"` SQL attributes of its Terms that are not deprecated).
    /// Written as `schema.saved_queries` only when there is one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub saved_queries: Vec<SavedQuery>,
}

/// One saved SQL query: `source` is `example_query` or `sql_attribute`, `term` the Term an
/// SQL attribute belongs to, and `fingerprint` the [`sql_fingerprint`] of `sql`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SavedQuery {
    pub name: String,
    pub sql: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub term: Option<String>,
    pub fingerprint: String,
}

/// SHA-256 (lowercase hex) of `sql` with every run of whitespace collapsed to one space and
/// the ends trimmed. auto-ontology-mcp (AOM-299) hashes the sqlglot-normalized form of SQL
/// that parses and falls back to this same whitespace-collapsed text only when it does not
/// parse, so the two fingerprints match only for that fallback.
pub fn sql_fingerprint(sql: &str) -> String {
    use sha2::{Digest, Sha256};
    let basis = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    Sha256::digest(basis.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Read through [`EntityTypeDefIn`], which rejects unknown keys but accepts the
/// `auto_ontology_mcp` names a `property_graph` output adds, so that output's schema
/// reads back as a schema.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(from = "EntityTypeDefIn")]
pub struct EntityTypeDef {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub properties: BTreeMap<String, PropertyDef>,
    #[serde(default)]
    pub keys: Vec<String>,
    /// Other names of the type: exact synonyms (`oboInOwl:hasExactSynonym`) in an OBO
    /// ontology. Related synonyms are in `related_synonyms`, broad and narrow ones in
    /// `broad_synonyms` and `narrow_synonyms`.
    #[serde(default)]
    pub synonyms: Vec<String>,
    /// Related terms that are not names of the type: `oboInOwl:hasRelatedSynonym` and
    /// `skos:altLabel`, written back as `oboInOwl:hasRelatedSynonym`. Never used to name the
    /// type here; Meta Ontology Lean (MOL-99) reads them as weaker synonym evidence (a
    /// `same` candidate `from: "synonym"`, below a label match).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_synonyms: Vec<String>,
    /// Broader terms (`oboInOwl:hasBroadSynonym`), written back as such. Not equivalent to
    /// the type, so never a name or synonym evidence: Meta Ontology Lean does not read them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broad_synonyms: Vec<String>,
    /// Narrower terms (`oboInOwl:hasNarrowSynonym`), written back as such; like
    /// `broad_synonyms`, never a name or synonym evidence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub narrow_synonyms: Vec<String>,
    /// The label text the type's name was made from when its IRI is a numbered id
    /// (`T cell` for `CL_0000084`, named `TCell`); written back as `skos:prefLabel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// IRI of this class in a public vocabulary (`https://schema.org/Organization`); used
    /// for the type in JSON-LD output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iri: Option<String>,
    /// Where `iri` came from: `user` (the schema) or `builtin` (the built-in schema.org
    /// table, a guess from the name). Set on every output schema that has an `iri`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iri_source: Option<IriSource>,
    /// Other IRIs for the same class (`owl:equivalentClass`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub same_as: Vec<String>,
    /// Parent entity type: this type inherits its properties, keys and relation ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subclass_of: Option<String>,
    /// Entity types no entity of this type can also be (`owl:disjointWith`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disjoint_with: Vec<String>,
    /// The columns or expressions the table's rows are partitioned by (`PARTITION BY RANGE
    /// (created_at)` -> `["created_at"]`, MySQL `YEAR(created)` kept as its SQL text, as
    /// auto-ontology-mcp AOM-243 writes `key_parts`). A storage hint, not a rule on the
    /// facts, so never a `constraints[]` entry; empty when not partitioned or not known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partition_key: Vec<String>,
    /// The reader added `name` to `properties`; the schema file declares no such property.
    /// Never written out: `property_graph` in strict mode uses it to leave out a `name`
    /// made from the key.
    #[serde(skip)]
    pub implied_name: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntityTypeDefIn {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    properties: BTreeMap<String, PropertyDef>,
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    synonyms: Vec<String>,
    #[serde(default)]
    related_synonyms: Vec<String>,
    #[serde(default)]
    broad_synonyms: Vec<String>,
    #[serde(default)]
    narrow_synonyms: Vec<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    iri: Option<String>,
    #[serde(default)]
    iri_source: Option<IriSource>,
    #[serde(default)]
    same_as: Vec<String>,
    #[serde(default)]
    subclass_of: Option<String>,
    #[serde(default)]
    disjoint_with: Vec<String>,
    #[serde(default)]
    partition_key: Vec<String>,
    /// Output only (`property_graph` 1.1): derived from the name, so ignored on read.
    #[serde(default, rename = "auto_ontology_mcp")]
    _store_names: Option<serde::de::IgnoredAny>,
}

impl From<EntityTypeDefIn> for EntityTypeDef {
    fn from(d: EntityTypeDefIn) -> Self {
        Self {
            name: d.name,
            description: d.description,
            properties: d.properties,
            keys: d.keys,
            synonyms: d.synonyms,
            related_synonyms: d.related_synonyms,
            broad_synonyms: d.broad_synonyms,
            narrow_synonyms: d.narrow_synonyms,
            label: d.label,
            iri: d.iri,
            iri_source: d.iri_source,
            same_as: d.same_as,
            subclass_of: d.subclass_of,
            disjoint_with: d.disjoint_with,
            partition_key: d.partition_key,
            implied_name: false,
        }
    }
}

impl EntityTypeDef {
    /// The oboInOwl synonym predicates (local names) the type is written with, each with
    /// its texts: exact synonyms are names; related ones (with `skos:altLabel` read in) are
    /// weaker synonym evidence for Meta Ontology Lean (MOL-99); broad and narrow ones are
    /// kept apart and are neither.
    pub fn synonym_predicates(&self) -> [(&'static str, &[String]); 4] {
        [
            ("hasExactSynonym", &self.synonyms),
            ("hasRelatedSynonym", &self.related_synonyms),
            ("hasBroadSynonym", &self.broad_synonyms),
            ("hasNarrowSynonym", &self.narrow_synonyms),
        ]
    }
}

/// Who set a type's `iri`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IriSource {
    /// Written in the schema (YAML, JSON, an OWL class's own IRI, a request).
    User,
    /// Filled from the built-in schema.org table by the type's name.
    Builtin,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PropertyDef {
    #[serde(rename = "type")]
    pub prop_type: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub enum_values: Option<Vec<String>>,
    /// Unit of measure of the value (`kg`, a QUDT unit IRI), kept as the schema wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Other names the property goes by in source data, such as table headers or JSON
    /// keys (`Full Name`, `성명`). Written `aliases` (or `labels`) in YAML and JSON, read
    /// from `rdfs:label` and `skos:altLabel` in OWL, and written back as `skos:altLabel`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

/// A relation type. Read through [`RelationTypeDefIn`]: with `roles` and no `source` /
/// `target`, the ends are the first two roles' types (the first role's type twice when
/// there is one role), so every reader that only knows binary relations still finds
/// both ends.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(try_from = "RelationTypeDefIn")]
pub struct RelationTypeDef {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// The source end. With `roles`, the first role's type.
    pub source: String,
    /// The target end. With `roles`, the second role's type.
    pub target: String,
    /// The named ends of an n-ary relation (`property_graph` 1.4): one relation fact
    /// links one entity (or several, for a `multivalued` role) per role, as Meta
    /// Ontology Lean (MOL-120) and LinkML `represents_relationship` classes read it.
    /// Empty for a binary relation, which keeps `source` and `target` only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<RoleDef>,
    #[serde(default)]
    pub properties: BTreeMap<String, PropertyDef>,
    #[serde(default)]
    pub cardinality: Option<String>,
    /// The label text the relation's name was made from when its IRI is a numbered id
    /// (`part of` for `BFO_0000050`, named `PART_OF`); written back as `skos:prefLabel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Other names a table column may give the relation's other end (`manager`, `boss`
    /// for `REPORTS_TO`). Written `aliases` in YAML and JSON, read from `skos:altLabel`
    /// in OWL and written back as `skos:altLabel`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// IRI of this property in a public vocabulary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iri: Option<String>,
    /// Where `iri` came from, as on [`EntityTypeDef::iri_source`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iri_source: Option<IriSource>,
    /// Other IRIs for the same property (`owl:equivalentProperty`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub same_as: Vec<String>,
    /// Parent relation type (`rdfs:subPropertyOf`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subclass_of: Option<String>,
    /// Relation types that never link the same source and target as this one at the
    /// same time (`owl:propertyDisjointWith`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disjoint_with: Vec<String>,
    /// The column pairs of a foreign key with more than one column, in the key's order:
    /// one relation is one join on all of them (`FOREIGN KEY (a, b) REFERENCES pairs (x, y)`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_columns: Vec<KeyColumn>,
    /// That key's name as auto-ontology-mcp writes it: `lines(a, b) → pairs(x, y)`,
    /// with `schema.` before a table when the source names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_name: Option<String>,
    /// The mark between several targets written in one table cell (`;`, `|`, `,`,
    /// `newline`): such a cell is always split, one target per value. Without it a
    /// column is split only when its values prove a list ([`list_cells`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub separator: Option<String>,
}

/// One named end of an n-ary relation type: `{name, type, required, multivalued, min,
/// max}`, as Meta Ontology Lean reads `schema.relation_types[].roles` (`required`
/// defaults to true, `multivalued` to false).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RoleDef {
    pub name: String,
    /// The entity type the role points to.
    #[serde(rename = "type")]
    pub role_type: String,
    #[serde(default = "yes")]
    pub required: bool,
    #[serde(default)]
    pub multivalued: bool,
    /// Fewest entities the role takes in one fact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<u64>,
    /// Most entities the role takes in one fact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u64>,
}

fn yes() -> bool {
    true
}

/// [`RelationTypeDef`] as written: `source` and `target` may be left out when `roles`
/// name the ends.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RelationTypeDefIn {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    roles: Vec<RoleDef>,
    #[serde(default)]
    properties: BTreeMap<String, PropertyDef>,
    #[serde(default)]
    cardinality: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    iri: Option<String>,
    #[serde(default)]
    iri_source: Option<IriSource>,
    #[serde(default)]
    same_as: Vec<String>,
    #[serde(default)]
    subclass_of: Option<String>,
    #[serde(default)]
    disjoint_with: Vec<String>,
    #[serde(default)]
    key_columns: Vec<KeyColumn>,
    #[serde(default)]
    key_name: Option<String>,
    #[serde(default)]
    separator: Option<String>,
}

impl TryFrom<RelationTypeDefIn> for RelationTypeDef {
    type Error = String;

    fn try_from(d: RelationTypeDefIn) -> std::result::Result<Self, String> {
        let role_end = |i: usize| {
            d.roles
                .get(i)
                .or_else(|| d.roles.first())
                .map(|r| r.role_type.clone())
        };
        let source = d.source.clone().or_else(|| role_end(0));
        let target = d.target.clone().or_else(|| role_end(1));
        let (Some(source), Some(target)) = (source, target) else {
            return Err(format!(
                "relation type '{}' needs `source` and `target`, or `roles`",
                d.name
            ));
        };
        Ok(Self {
            name: d.name,
            description: d.description,
            source,
            target,
            roles: d.roles,
            properties: d.properties,
            cardinality: d.cardinality,
            label: d.label,
            aliases: d.aliases,
            iri: d.iri,
            iri_source: d.iri_source,
            same_as: d.same_as,
            subclass_of: d.subclass_of,
            disjoint_with: d.disjoint_with,
            key_columns: d.key_columns,
            key_name: d.key_name,
            separator: d.separator,
        })
    }
}

impl RelationTypeDef {
    /// True for an n-ary relation (one with `roles`).
    pub fn is_nary(&self) -> bool {
        !self.roles.is_empty()
    }

    /// The role named `name`.
    pub fn role(&self, name: &str) -> Option<&RoleDef> {
        self.roles.iter().find(|r| r.name == name)
    }

    /// Roles name at least two distinct ends, each an entity type, with `min <= max`;
    /// `source` and `target` are the first two roles' types.
    fn validate_roles(&self, entity_names: &HashSet<String>) -> Result<()> {
        if self.roles.is_empty() {
            return Ok(());
        }
        let bad = |why: String| {
            Err(EngineError::InvalidSchema(format!(
                "relation '{}' {why}",
                self.name
            )))
        };
        if self.roles.len() < 2 {
            return bad("has one role; a relation with `roles` names at least two".into());
        }
        let mut seen = HashSet::new();
        for r in &self.roles {
            if r.name.trim().is_empty() {
                return bad("has a role with no name".into());
            }
            if !seen.insert(r.name.as_str()) {
                return bad(format!("has two roles named '{}'", r.name));
            }
            if !entity_names.contains(r.role_type.as_str()) {
                return bad(format!(
                    "role '{}' references unknown entity type '{}'",
                    r.name, r.role_type
                ));
            }
            if let (Some(lo), Some(hi)) = (r.min, r.max) {
                if lo > hi {
                    return bad(format!("role '{}' has min {lo} above max {hi}", r.name));
                }
            }
        }
        if self.source != self.roles[0].role_type || self.target != self.roles[1].role_type {
            return bad(format!(
                "has source '{}' and target '{}', but its first two roles are '{}' and '{}' (leave source and target out, or name the roles' types)",
                self.source, self.target, self.roles[0].role_type, self.roles[1].role_type
            ));
        }
        Ok(())
    }
}

/// One column pair of a multi-column foreign key: `source` on the relation's source
/// type, `target` on its target type.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct KeyColumn {
    pub source: String,
    pub target: String,
}

/// auto-ontology-mcp's name of a key: `src(a, b) → dst(x, y)`.
pub fn key_name(source_table: &str, target_table: &str, columns: &[KeyColumn]) -> String {
    let side = |f: fn(&KeyColumn) -> &str| columns.iter().map(f).collect::<Vec<_>>().join(", ");
    format!(
        "{source_table}({}) \u{2192} {target_table}({})",
        side(|k| k.source.as_str()),
        side(|k| k.target.as_str())
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SchemaConstraint {
    pub kind: String,
    pub target: String,
    #[serde(default)]
    pub params: Value,
}

impl OntologySchema {
    /// Parses a schema a model wrote, accepting the shapes models commonly return besides the
    /// canonical one: `properties` as a list of `{name, type, ...}` objects, a property given
    /// as a bare type string (`"age": "number"`), a schema wrapped in `{"schema": {...}}`, and
    /// `entities` / `relations` instead of `entity_types` / `relation_types`.
    /// [`Self::from_model_value`] on a model's raw reply: code fences and text around the
    /// JSON object are ignored.
    pub fn from_model_text(raw: &str) -> std::result::Result<Self, String> {
        let t = raw.trim();
        let v = serde_json::from_str::<Value>(t).or_else(|e| {
            let (Some(a), Some(b)) = (t.find('{'), t.rfind('}')) else {
                return Err(e);
            };
            if b <= a {
                return Err(e);
            }
            serde_json::from_str::<Value>(&t[a..=b])
        });
        Self::from_model_value(v.map_err(|e| e.to_string())?)
    }

    pub fn from_model_value(mut v: Value) -> std::result::Result<Self, String> {
        if let Some(inner) = v
            .get("schema")
            .or_else(|| v.get("ontology_schema"))
            .filter(|x| x.is_object())
        {
            v = inner.clone();
        }
        if let Value::Object(root) = &mut v {
            for (alias, canon) in [
                ("entities", "entity_types"),
                ("relations", "relation_types"),
            ] {
                if !root.contains_key(canon) {
                    if let Some(x) = root.remove(alias) {
                        root.insert(canon.to_string(), x);
                    }
                }
            }
            for list in ["entity_types", "relation_types"] {
                let Some(Value::Array(items)) = root.get_mut(list) else {
                    continue;
                };
                for item in items.iter_mut() {
                    let Some(obj) = item.as_object_mut() else {
                        continue;
                    };
                    if let Some(props) = obj.get_mut("properties") {
                        *props = normalize_model_properties(std::mem::take(props));
                    }
                }
            }
        }
        // Rules a model wrote next to a property (`pattern`, `min`, `enum`) become
        // constraints before the keys the schema does not know are dropped.
        if let Err(e) = desugar_inline_rules(&mut v, true) {
            tracing::warn!(error = %e, "schema: inline rules a model wrote were not compiled");
        }
        // A model may add keys of its own (`examples`, `notes`): drop them instead of failing.
        prune_unknown_keys(&mut v);
        serde_json::from_value(v).map_err(|e| e.to_string())
    }

    /// Entity type `ty` is `ancestor` or a subtype of it (`subclass_of`, transitively).
    pub fn is_a(&self, ty: &str, ancestor: &str) -> bool {
        let mut cur = Some(ty.to_string());
        let mut hops = 0;
        while let Some(t) = cur {
            if t == ancestor {
                return true;
            }
            hops += 1;
            if hops > self.entity_types.len() {
                return false;
            }
            cur = self
                .entity_types
                .iter()
                .find(|e| e.name == t)
                .and_then(|e| e.subclass_of.clone());
        }
        false
    }

    fn ancestors<'a>(&'a self, ty: &'a str) -> Vec<&'a str> {
        let mut out = Vec::new();
        let mut cur = Some(ty);
        let mut hops = 0;
        while let Some(t) = cur {
            if out.contains(&t) {
                break;
            }
            out.push(t);
            hops += 1;
            if hops > self.entity_types.len() {
                break;
            }
            cur = self
                .entity_types
                .iter()
                .find(|e| e.name == t)
                .and_then(|e| e.subclass_of.as_deref());
        }
        out
    }

    /// Relation type `rel` is `ancestor` or a sub-relation of it (`subclass_of`, transitively).
    pub fn is_sub_relation(&self, rel: &str, ancestor: &str) -> bool {
        self.relation_ancestors(rel).contains(&ancestor)
    }

    /// `rel` followed by its `subclass_of` ancestor relation types (cycle-safe).
    pub fn relation_ancestors<'a>(&'a self, rel: &'a str) -> Vec<&'a str> {
        let mut out = Vec::new();
        let mut cur = Some(rel);
        let mut hops = 0;
        while let Some(r) = cur {
            if out.contains(&r) {
                break;
            }
            out.push(r);
            hops += 1;
            if hops > self.relation_types.len() {
                break;
            }
            cur = self
                .relation_types
                .iter()
                .find(|rt| rt.name == r)
                .and_then(|rt| rt.subclass_of.as_deref());
        }
        out
    }

    /// Non-wildcard `source` types declared on `rel` and all of its `subclass_of` ancestors.
    pub fn relation_source_types<'a>(&'a self, rel: &'a str) -> Vec<&'a str> {
        let mut out = Vec::new();
        for anc in self.relation_ancestors(rel) {
            if let Some(rt) = self.relation_types.iter().find(|r| r.name == anc) {
                if rt.source != "*" && !out.contains(&rt.source.as_str()) {
                    out.push(rt.source.as_str());
                }
            }
        }
        out
    }

    /// Non-wildcard `target` types declared on `rel` and all of its `subclass_of` ancestors.
    pub fn relation_target_types<'a>(&'a self, rel: &'a str) -> Vec<&'a str> {
        let mut out = Vec::new();
        for anc in self.relation_ancestors(rel) {
            if let Some(rt) = self.relation_types.iter().find(|r| r.name == anc) {
                if rt.target != "*" && !out.contains(&rt.target.as_str()) {
                    out.push(rt.target.as_str());
                }
            }
        }
        out
    }

    /// True when `source_type` and `target_type` satisfy every non-wildcard `source` and
    /// `target` restriction declared on `rel` and all of its `subclass_of` ancestors.
    pub fn relation_endpoints_match(
        &self,
        rel: &str,
        source_type: &str,
        target_type: &str,
    ) -> bool {
        self.relation_source_types(rel)
            .into_iter()
            .all(|req| self.is_a(source_type, req))
            && self
                .relation_target_types(rel)
                .into_iter()
                .all(|req| self.is_a(target_type, req))
    }

    /// Merged properties of `rel` and its `subclass_of` ancestors (child definitions win).
    pub fn relation_properties(&self, rel: &str) -> BTreeMap<String, PropertyDef> {
        let mut props = BTreeMap::new();
        for anc in self.relation_ancestors(rel) {
            if let Some(rt) = self.relation_types.iter().find(|r| r.name == anc) {
                for (k, v) in &rt.properties {
                    props.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        props
    }

    /// True when `a` and `b` are declared disjoint — directly or via any `subclass_of`
    /// ancestor on either side (symmetric and inherited).
    pub fn are_disjoint(&self, a: &str, b: &str) -> bool {
        let anc_a = self.ancestors(a);
        let anc_b = self.ancestors(b);
        let listed = |src: &[&str], dst: &[&str]| {
            src.iter().any(|&ty| {
                self.entity_types
                    .iter()
                    .find(|e| e.name == ty)
                    .is_some_and(|e| e.disjoint_with.iter().any(|d| dst.contains(&d.as_str())))
            })
        };
        listed(&anc_a, &anc_b) || listed(&anc_b, &anc_a)
    }

    /// True when relation types `a` and `b` are declared disjoint
    /// (`owl:propertyDisjointWith`) — directly or via any `subclass_of` ancestor on either
    /// side (symmetric and inherited).
    pub fn are_relations_disjoint(&self, a: &str, b: &str) -> bool {
        let anc_a = self.relation_ancestors(a);
        let anc_b = self.relation_ancestors(b);
        let listed = |src: &[&str], dst: &[&str]| {
            src.iter().any(|&r| {
                self.relation_types
                    .iter()
                    .find(|rt| rt.name == r)
                    .is_some_and(|rt| rt.disjoint_with.iter().any(|d| dst.contains(&d.as_str())))
            })
        };
        listed(&anc_a, &anc_b) || listed(&anc_b, &anc_a)
    }

    /// True when `rel` or one of its `subclass_of` ancestors carries a constraint of `kind`
    /// (`irreflexive`, `asymmetric`): a sub-relation obeys its parent's rule.
    pub fn relation_has_constraint(&self, rel: &str, kind: ConstraintKind) -> bool {
        let anc = self.relation_ancestors(rel);
        self.constraints
            .iter()
            .any(|c| ConstraintKind::parse(&c.kind) == Some(kind) && anc.contains(&c.target.trim()))
    }

    /// Copies each parent's properties and keys into its subtypes (a subtype's own
    /// definitions win), and copies parent relation properties into sub-relations without
    /// overwriting explicit `source` / `target` declarations. Relation ends accept subtypes
    /// through [`Self::is_a`].
    pub fn expand_inheritance(&mut self) {
        for i in 0..self.entity_types.len() {
            let mut chain = Vec::new();
            let mut cur = self.entity_types[i].subclass_of.clone();
            while let Some(p) = cur {
                if chain.contains(&p) || p == self.entity_types[i].name {
                    break;
                }
                let parent = self.entity_types.iter().find(|e| e.name == p).cloned();
                chain.push(p);
                cur = parent.as_ref().and_then(|e| e.subclass_of.clone());
                if let Some(parent) = parent {
                    let child = &mut self.entity_types[i];
                    for (k, v) in parent.properties {
                        child.properties.entry(k).or_insert(v);
                    }
                    for k in parent.keys {
                        if !child.keys.contains(&k) {
                            child.keys.push(k);
                        }
                    }
                }
            }
            if !chain.is_empty() {
                tracing::debug!(entity_type = %self.entity_types[i].name, parents = ?chain, "inherited properties and keys");
            }
        }
        for i in 0..self.relation_types.len() {
            let mut chain = Vec::new();
            let mut cur = self.relation_types[i].subclass_of.clone();
            while let Some(p) = cur {
                if chain.contains(&p) || p == self.relation_types[i].name {
                    break;
                }
                let parent = self.relation_types.iter().find(|r| r.name == p).cloned();
                chain.push(p);
                cur = parent.as_ref().and_then(|r| r.subclass_of.clone());
                if let Some(parent) = parent {
                    let child = &mut self.relation_types[i];
                    for (k, v) in parent.properties {
                        child.properties.entry(k).or_insert(v);
                    }
                }
            }
            if !chain.is_empty() {
                tracing::debug!(relation_type = %self.relation_types[i].name, parents = ?chain, "inherited relation properties");
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.entity_types.is_empty() {
            return Err(EngineError::InvalidSchema(
                "ontology_schema.entity_types must not be empty".to_string(),
            ));
        }

        let mut entity_names = HashSet::new();
        for et in &self.entity_types {
            let trimmed = et.name.trim();
            if trimmed.is_empty() {
                return Err(EngineError::InvalidSchema(
                    "entity type name must not be empty".to_string(),
                ));
            }
            if !entity_names.insert(trimmed.to_string()) {
                return Err(EngineError::InvalidSchema(format!(
                    "duplicate entity type: '{}'",
                    trimmed
                )));
            }
            for (prop_name, prop_def) in &et.properties {
                if prop_name.trim().is_empty() {
                    return Err(EngineError::InvalidSchema(format!(
                        "empty property name in entity type '{}'",
                        et.name
                    )));
                }
                if !is_valid_property_type(&prop_def.prop_type) {
                    return Err(EngineError::InvalidSchema(format!(
                        "unsupported property type '{}' on '{}.{}'",
                        prop_def.prop_type, et.name, prop_name
                    )));
                }
            }
        }

        for et in &self.entity_types {
            if let Some(p) = &et.subclass_of {
                if !entity_names.contains(p.as_str()) {
                    return Err(EngineError::InvalidSchema(format!(
                        "entity type '{}' has subclass_of '{}', which is not an entity type",
                        et.name, p
                    )));
                }
                if self.is_a(p, &et.name) {
                    return Err(EngineError::InvalidSchema(format!(
                        "entity type '{}' is its own ancestor through subclass_of",
                        et.name
                    )));
                }
            }
            for d in &et.disjoint_with {
                if !entity_names.contains(d.as_str()) {
                    return Err(EngineError::InvalidSchema(format!(
                        "entity type '{}' has disjoint_with '{}', which is not an entity type",
                        et.name, d
                    )));
                }
                if *d == et.name || self.is_a(&et.name, d) || self.is_a(d, &et.name) {
                    return Err(EngineError::InvalidSchema(format!(
                        "entity type '{}' cannot be disjoint with '{}', its own type or a subtype or parent of it",
                        et.name, d
                    )));
                }
            }
        }

        let mut rel_names = HashSet::new();
        for rt in &self.relation_types {
            let trimmed = rt.name.trim();
            if trimmed.is_empty() {
                return Err(EngineError::InvalidSchema(
                    "relation type name must not be empty".to_string(),
                ));
            }
            if !rel_names.insert(trimmed.to_string()) {
                return Err(EngineError::InvalidSchema(format!(
                    "duplicate relation type: '{}'",
                    trimmed
                )));
            }
            if rt.source != "*" && !entity_names.contains(rt.source.as_str()) {
                return Err(EngineError::InvalidSchema(format!(
                    "relation '{}' references unknown source entity type '{}'",
                    rt.name, rt.source
                )));
            }
            if rt.target != "*" && !entity_names.contains(rt.target.as_str()) {
                return Err(EngineError::InvalidSchema(format!(
                    "relation '{}' references unknown target entity type '{}'",
                    rt.name, rt.target
                )));
            }
            if let Some(ref c) = rt.cardinality {
                if Cardinality::parse(c).is_none() {
                    return Err(EngineError::InvalidSchema(format!(
                        "relation '{}' has unsupported cardinality '{}' (use one_to_one, one_to_many, many_to_one or many_to_many)",
                        rt.name, c
                    )));
                }
            }
            rt.validate_roles(&entity_names)?;
            for (prop_name, prop_def) in &rt.properties {
                if prop_name.trim().is_empty() {
                    return Err(EngineError::InvalidSchema(format!(
                        "empty property name in relation type '{}'",
                        rt.name
                    )));
                }
                if !is_valid_property_type(&prop_def.prop_type) {
                    return Err(EngineError::InvalidSchema(format!(
                        "unsupported property type '{}' on '{}.{}'",
                        prop_def.prop_type, rt.name, prop_name
                    )));
                }
            }
        }

        for rt in &self.relation_types {
            if let Some(p) = &rt.subclass_of {
                if !rel_names.contains(p.as_str()) {
                    return Err(EngineError::InvalidSchema(format!(
                        "relation type '{}' has subclass_of '{}', which is not a relation type",
                        rt.name, p
                    )));
                }
                if self.is_sub_relation(p, &rt.name) {
                    return Err(EngineError::InvalidSchema(format!(
                        "relation type '{}' is its own ancestor through subclass_of",
                        rt.name
                    )));
                }
            }
            for d in &rt.disjoint_with {
                if !rel_names.contains(d.as_str()) {
                    return Err(EngineError::InvalidSchema(format!(
                        "relation type '{}' has disjoint_with '{}', which is not a relation type",
                        rt.name, d
                    )));
                }
                if *d == rt.name
                    || self.is_sub_relation(&rt.name, d)
                    || self.is_sub_relation(d, &rt.name)
                {
                    return Err(EngineError::InvalidSchema(format!(
                        "relation type '{}' cannot be disjoint with '{}', itself or a sub-relation or parent of it",
                        rt.name, d
                    )));
                }
            }
        }

        for c in &self.constraints {
            self.check_constraint(c, &entity_names, &rel_names)?;
        }
        // A symmetric relation states `y -> x` for every `x -> y`, which an asymmetric
        // one (or a sub-relation of one) forbids: only an empty relation obeys both.
        for c in self
            .constraints
            .iter()
            .filter(|c| ConstraintKind::parse(&c.kind) == Some(ConstraintKind::Symmetric))
        {
            let r = c.target.trim();
            if self.relation_has_constraint(r, ConstraintKind::Asymmetric) {
                return Err(EngineError::InvalidSchema(format!(
                    "relation type '{r}' cannot be both symmetric and asymmetric"
                )));
            }
        }

        for c in &self.constraints {
            let r = c.target.trim();
            if ConstraintKind::parse(&c.kind) == Some(ConstraintKind::Reflexive)
                && self.relation_is(r, ConstraintKind::Irreflexive)
            {
                return Err(EngineError::InvalidSchema(format!(
                    "relation type '{r}' cannot be both reflexive and irreflexive"
                )));
            }
        }

        Ok(())
    }

    /// True when relation `rel` itself declares the characteristic. Unlike
    /// [`Self::relation_has_constraint`], a parent's characteristic is not passed down.
    pub fn relation_is(&self, rel: &str, kind: ConstraintKind) -> bool {
        self.constraints
            .iter()
            .any(|c| ConstraintKind::parse(&c.kind) == Some(kind) && c.target.trim() == rel)
    }

    /// Each `inverse_of` pair once, in schema order: `(a, b)` and `(b, a)` are one pair,
    /// and the first one stated is kept.
    pub fn inverse_pairs(&self) -> Vec<(&str, &str)> {
        let mut out: Vec<(&str, &str)> = Vec::new();
        for c in &self.constraints {
            if ConstraintKind::parse(&c.kind) != Some(ConstraintKind::InverseOf) {
                continue;
            }
            let Some(b) = c.inverse_relation() else {
                continue;
            };
            let a = c.target.trim();
            if !out
                .iter()
                .any(|&(x, y)| (x == a && y == b) || (x == b && y == a))
            {
                out.push((a, b));
            }
        }
        out
    }

    /// The relation types `rel` is the inverse of, from `inverse_of` stated on either side.
    pub fn inverses_of<'a>(&'a self, rel: &str) -> Vec<&'a str> {
        let mut out = Vec::new();
        for (a, b) in self.inverse_pairs() {
            let other = if a == rel {
                b
            } else if b == rel {
                a
            } else {
                continue;
            };
            if !out.contains(&other) {
                out.push(other);
            }
        }
        out
    }

    /// One line per property whose `unit` names no unit this engine knows (see
    /// [`units::lookup`]: symbols, names, Korean names, UCUM codes and QUDT IRIs all
    /// resolve to one unit), for `meta.warnings`: its values are not converted.
    pub fn unit_warnings(&self) -> Vec<String> {
        let entity = self
            .entity_types
            .iter()
            .map(|t| (t.name.as_str(), &t.properties));
        let relation = self
            .relation_types
            .iter()
            .map(|t| (t.name.as_str(), &t.properties));
        let out: Vec<String> = entity
            .chain(relation)
            .flat_map(|(ty, props)| {
                props.iter().filter_map(move |(p, def)| {
                    let unit = def.unit.as_deref()?;
                    units::lookup(unit).is_none().then(|| {
                        format!("{ty}.{p}: unit \"{unit}\" is not a known unit; its values are not converted")
                    })
                })
            })
            .collect();
        if !out.is_empty() {
            tracing::info!(
                count = out.len(),
                "schema units not known; values in them are not converted"
            );
        }
        out
    }

    /// Schema rules that load but that reasoners may refuse or that look like a slip, one
    /// plain-English line each, for `meta.warnings`: a `transitive` relation with a
    /// single-valued cardinality, `irreflexive` or `asymmetric` rule, or `disjoint_with`
    /// (OWL 2 DL allows these only on simple properties, and a transitive one is not), and
    /// an `inverse_of` pair whose ends are not each other's swapped source and target.
    pub fn relation_rule_warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        for rt in &self.relation_types {
            let r = rt.name.as_str();
            if !self.relation_is(r, ConstraintKind::Transitive) {
                continue;
            }
            let mut simple_only: Vec<String> = Vec::new();
            if let Some(card) = self
                .cardinality_of(r)
                .filter(|c| c.single_target() || c.single_source())
            {
                simple_only.push(format!("cardinality {}", card.as_str()));
            }
            for (kind, name) in [
                (ConstraintKind::Irreflexive, "irreflexive"),
                (ConstraintKind::Asymmetric, "asymmetric"),
            ] {
                if self.relation_has_constraint(r, kind) {
                    simple_only.push(name.into());
                }
            }
            if !rt.disjoint_with.is_empty() {
                simple_only.push(format!("disjoint_with {}", rt.disjoint_with.join(", ")));
            }
            if !simple_only.is_empty() {
                out.push(format!(
                    "relation '{r}' is transitive and also has {}: OWL 2 DL allows these only on a simple (non-transitive) property, so a DL reasoner such as HermiT may refuse the ontology",
                    simple_only.join(", ")
                ));
            }
        }
        let ends = |n: &str| {
            self.relation_types
                .iter()
                .find(|r| r.name == n)
                .map(|r| (r.source.as_str(), r.target.as_str()))
        };
        let differ = |x: &str, y: &str| x != "*" && y != "*" && x != y;
        for (a, b) in self.inverse_pairs() {
            let (Some((a_src, a_tgt)), Some((b_src, b_tgt))) = (ends(a), ends(b)) else {
                continue;
            };
            if differ(a_src, b_tgt) || differ(a_tgt, b_src) {
                out.push(format!(
                    "relation '{a}' ({a_src} -> {a_tgt}) is the inverse of '{b}' ({b_src} -> {b_tgt}), but their ends are not swapped: the inverse of {a_src} -> {a_tgt} runs {a_tgt} -> {a_src}"
                ));
            }
        }
        for w in &out {
            tracing::debug!("{w}");
        }
        out
    }

    fn check_constraint(
        &self,
        c: &SchemaConstraint,
        entity_names: &HashSet<String>,
        rel_names: &HashSet<String>,
    ) -> Result<()> {
        let bad = |why: String| {
            Err(EngineError::InvalidSchema(format!(
                "constraint '{}' on '{}': {why}",
                c.kind, c.target
            )))
        };
        let Some(kind) = ConstraintKind::parse(&c.kind) else {
            return bad(format!(
                "unsupported kind (use one of {})",
                ConstraintKind::NAMES.join(", ")
            ));
        };
        let (ty, prop) = c.split_target();
        let is_entity = entity_names.contains(ty);
        let is_rel = rel_names.contains(ty);
        if !is_entity && !is_rel {
            return bad(format!("unknown entity or relation type '{ty}'"));
        }
        let needs_prop = matches!(
            kind,
            ConstraintKind::Unique
                | ConstraintKind::Required
                | ConstraintKind::Enum
                | ConstraintKind::Range
                | ConstraintKind::Pattern
                | ConstraintKind::LessThan
        );
        let together = kind == ConstraintKind::Unique && c.properties().len() >= 2;
        if needs_prop && c.property().is_none() && prop.is_none() && !together {
            return bad("needs a property: target `Type.property` or params.property".into());
        }
        match kind {
            ConstraintKind::Enum => {
                if c.params.get("values").and_then(Value::as_array).is_none() {
                    return bad("params.values must be an array".into());
                }
            }
            ConstraintKind::Range => {
                if RANGE_BOUNDS.iter().all(|k| c.params.get(*k).is_none()) {
                    return bad("params needs min, max, min_length and/or max_length".into());
                }
                for k in ["min_exclusive", "max_exclusive"] {
                    if c.params.get(k).is_some_and(|v| !v.is_boolean()) {
                        return bad(format!("params.{k} must be true or false"));
                    }
                }
                for k in ["min_length", "max_length"] {
                    if c.params.get(k).is_some_and(|v| v.as_u64().is_none()) {
                        return bad(format!("params.{k} must be a whole number"));
                    }
                }
            }
            ConstraintKind::Pattern => {
                if c.params.get("pattern").and_then(Value::as_str).is_none() {
                    return bad("params.pattern must be a string".into());
                }
                if let Some(Err(e)) = constraint_pattern(&c.params) {
                    return bad(format!("invalid pattern: {e}"));
                }
            }
            ConstraintKind::Cardinality => {
                if !is_rel {
                    return bad("target must be a relation type".into());
                }
                let raw = c.params.get("cardinality").and_then(Value::as_str);
                if raw.and_then(Cardinality::parse).is_none() {
                    return bad("params.cardinality must be one_to_one, one_to_many, many_to_one or many_to_many".into());
                }
            }
            ConstraintKind::Reflexive => {
                if !is_rel || prop.is_some() {
                    return bad("target must be a relation type".into());
                }
            }
            ConstraintKind::SelfRelation | ConstraintKind::SelfRev => {
                if !is_entity || prop.is_some() {
                    return bad("target must be an entity type".into());
                }
                if !c.self_relation().is_some_and(|r| rel_names.contains(r)) {
                    return bad("params.relation must name a relation type".into());
                }
            }
            ConstraintKind::Irreflexive
            | ConstraintKind::Asymmetric
            | ConstraintKind::Symmetric
            | ConstraintKind::Transitive => {
                if !is_rel {
                    return bad("target must be a relation type".into());
                }
            }
            ConstraintKind::InverseOf => {
                if !is_rel {
                    return bad("target must be a relation type".into());
                }
                match c.inverse_relation() {
                    Some(r) if rel_names.contains(r) => {}
                    Some(r) => {
                        return bad(format!("params.relation names unknown relation type '{r}'"))
                    }
                    None => {
                        return bad("params.relation must name the inverse relation type".into())
                    }
                }
            }
            ConstraintKind::PropertyChain => {
                if !is_rel {
                    return bad("target must be a relation type".into());
                }
                let Some(chain) = c.params.get("chain").and_then(Value::as_array) else {
                    return bad("params.chain must list at least two relation types".into());
                };
                let names: Vec<&str> = chain.iter().filter_map(Value::as_str).collect();
                if names.len() < 2 || names.len() != chain.len() {
                    return bad("params.chain must list at least two relation types".into());
                }
                if let Some(u) = names.iter().find(|n| !rel_names.contains(**n)) {
                    return bad(format!("params.chain names unknown relation type '{u}'"));
                }
            }
            ConstraintKind::RelationCount => {
                if !is_entity {
                    return bad("target must be an entity type".into());
                }
                let rel = match c.params.get("relation").and_then(Value::as_str) {
                    Some(r) if rel_names.contains(r) => r,
                    _ => return bad("params.relation must name a relation type".into()),
                };
                let min = c.params.get("min").and_then(Value::as_u64);
                let max = c.params.get("max").and_then(Value::as_u64);
                if min.is_none() && max.is_none() {
                    return bad("params needs integer min and/or max".into());
                }
                if let (Some(lo), Some(hi)) = (min, max) {
                    if lo > hi {
                        return bad(format!("params.min ({lo}) cannot exceed params.max ({hi})"));
                    }
                }
                let incoming = match c.params.get("direction").and_then(Value::as_str) {
                    None | Some("out") => false,
                    Some("in") => true,
                    Some(_) => return bad("params.direction must be 'out' or 'in'".into()),
                };
                if let Some(lo) = min.filter(|&m| m > 1) {
                    if let Some(card) = self.cardinality_of(rel) {
                        if !incoming && card.single_target() {
                            return bad(format!(
                                "outgoing min ({lo}) conflicts with '{rel}' cardinality '{}'",
                                card.as_str()
                            ));
                        }
                        if incoming && card.single_source() {
                            return bad(format!(
                                "incoming min ({lo}) conflicts with '{rel}' cardinality '{}'",
                                card.as_str()
                            ));
                        }
                    }
                }
            }
            ConstraintKind::DifferentFrom => {
                if !is_entity {
                    return bad("target must be an entity type".into());
                }
                let names = c.members();
                let distinct: HashSet<String> = names
                    .iter()
                    .map(|n| crate::ir::identity::name_form(n))
                    .collect();
                if names.len() < 2 || distinct.len() < names.len() || distinct.contains("") {
                    return bad("params.members must list at least two different names".into());
                }
            }
            ConstraintKind::LessThan => {
                if let Some(obj) = c.params.as_object() {
                    for k in obj.keys() {
                        if !LESS_THAN_KEYS.contains(&k.as_str()) {
                            let hint = closest(k, LESS_THAN_KEYS)
                                .map(|c| format!(" (did you mean '{c}'?)"))
                                .unwrap_or_else(|| {
                                    format!(" (known: {})", LESS_THAN_KEYS.join(", "))
                                });
                            return bad(format!("params: unknown key '{k}'{hint}"));
                        }
                    }
                }
                let Some(other) = c.less_than_other() else {
                    return bad("params.other must name the property to compare with".into());
                };
                if Some(other) == c.property() {
                    return bad(format!("params.other '{other}' is the property itself"));
                }
                if c.params.get("or_equals").is_some_and(|v| !v.is_boolean()) {
                    return bad("params.or_equals must be true or false".into());
                }
            }
            ConstraintKind::Unique | ConstraintKind::Required => {}
        }
        Ok(())
    }

    /// Relation cardinality, combining `RelationTypeDef.cardinality` and `cardinality`
    /// constraints from `relation` and all of its `subclass_of` ancestors
    /// (`many_to_one` + `one_to_many` => `one_to_one`).
    pub fn cardinality_of(&self, relation: &str) -> Option<Cardinality> {
        let mut found = false;
        let mut single_target = false;
        let mut single_source = false;
        let mut combine = |card: Cardinality| {
            found = true;
            single_target |= card.single_target();
            single_source |= card.single_source();
        };
        for anc in self.relation_ancestors(relation) {
            for c in self
                .constraints
                .iter()
                .filter(|c| ConstraintKind::parse(&c.kind) == Some(ConstraintKind::Cardinality))
                .filter(|c| c.target == anc)
            {
                if let Some(card) = c
                    .params
                    .get("cardinality")
                    .and_then(Value::as_str)
                    .and_then(Cardinality::parse)
                {
                    combine(card);
                }
            }
            if let Some(card) = self
                .relation_types
                .iter()
                .find(|r| r.name == anc)
                .and_then(|r| r.cardinality.as_deref())
                .and_then(Cardinality::parse)
            {
                combine(card);
            }
        }
        if !found {
            return None;
        }
        Some(match (single_target, single_source) {
            (true, true) => Cardinality::OneToOne,
            (true, false) => Cardinality::ManyToOne,
            (false, true) => Cardinality::OneToMany,
            (false, false) => Cardinality::ManyToMany,
        })
    }

    /// BLAKE3 of the schema with its constraints in a fixed order, so the same rules
    /// written next to properties or in `constraints`, in any order, give one cache key.
    pub fn canonical_hash(&self) -> String {
        let key = |c: &SchemaConstraint| serde_json::to_string(c).unwrap_or_default();
        let sorted = self
            .constraints
            .windows(2)
            .all(|w| key(&w[0]) <= key(&w[1]));
        let bytes = if sorted {
            serde_json::to_vec(self)
        } else {
            let mut s = self.clone();
            s.constraints.sort_by_cached_key(key);
            serde_json::to_vec(&s)
        }
        .unwrap_or_default();
        blake3::hash(&bytes).to_hex().to_string()
    }

    /// Compiles this ontology schema into a JSON Schema suitable for Structured Output requests.
    pub fn compile_json_schema(&self, mode: SchemaMode) -> Value {
        let entity_type_names: Vec<Value> = self
            .entity_types
            .iter()
            .map(|e| Value::String(e.name.clone()))
            .collect();
        let relation_type_names: Vec<Value> = self
            .relation_types
            .iter()
            .map(|r| Value::String(r.name.clone()))
            .collect();

        let entity_type_schema = if mode == SchemaMode::Strict && !entity_type_names.is_empty() {
            json!({ "type": "string", "enum": entity_type_names })
        } else {
            json!({ "type": "string" })
        };

        let relation_type_schema = if mode == SchemaMode::Strict && !relation_type_names.is_empty()
        {
            json!({ "type": "string", "enum": relation_type_names })
        } else {
            json!({ "type": "string" })
        };

        let mut root_props = serde_json::Map::new();
        root_props.insert(
            "entities".to_string(),
            json!({
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["id", "type", "name", "properties"],
                    "properties": {
                        "id": { "type": "string" },
                        "type": entity_type_schema,
                        "name": { "type": "string" },
                        "properties": { "type": "object" },
                        "aliases": { "type": "array", "items": { "type": "string" } },
                        "evidence": { "type": "string" }
                    }
                }
            }),
        );
        root_props.insert(
            "relations".to_string(),
            json!({
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["type", "source_id", "target_id"],
                    "properties": {
                        "id": { "type": "string" },
                        "type": relation_type_schema,
                        "source_id": { "type": "string" },
                        "target_id": { "type": "string" },
                        "properties": { "type": "object" },
                        "evidence": { "type": "string" }
                    }
                }
            }),
        );

        if mode == SchemaMode::Hybrid {
            root_props.insert(
                "proposed_extensions".to_string(),
                json!({
                    "type": "object",
                    "properties": {
                        "entity_types": { "type": "array" },
                        "relation_types": { "type": "array" }
                    }
                }),
            );
        }

        json!({
            "type": "object",
            "required": ["entities", "relations"],
            "properties": Value::Object(root_props)
        })
    }
}

/// How many edges of one relation type an entity may have on each side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cardinality {
    OneToOne,
    /// Each source has at most one target (e.g. `Order -PLACED_BY-> Customer`).
    ManyToOne,
    /// Each target has at most one source (e.g. `Customer -PLACED-> Order`).
    OneToMany,
    ManyToMany,
}

impl Cardinality {
    pub fn parse(raw: &str) -> Option<Self> {
        let k: String = raw
            .trim()
            .to_lowercase()
            .chars()
            .map(|c| if c == '-' || c == ' ' { '_' } else { c })
            .collect();
        Some(match k.as_str() {
            "one_to_one" | "1:1" | "1_1" | "1..1" => Self::OneToOne,
            "many_to_one" | "n:1" | "m:1" | "*:1" | "n_1" | "functional" | "single"
            | "single_valued" => Self::ManyToOne,
            "one_to_many" | "1:n" | "1:m" | "1:*" | "1_n" => Self::OneToMany,
            "many_to_many" | "n:m" | "m:n" | "n:n" | "*:*" | "n_m" => Self::ManyToMany,
            _ => return None,
        })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OneToOne => "one_to_one",
            Self::ManyToOne => "many_to_one",
            Self::OneToMany => "one_to_many",
            Self::ManyToMany => "many_to_many",
        }
    }

    /// At most one target per source.
    pub fn single_target(&self) -> bool {
        matches!(self, Self::OneToOne | Self::ManyToOne)
    }

    /// At most one source per target.
    pub fn single_source(&self) -> bool {
        matches!(self, Self::OneToOne | Self::OneToMany)
    }
}

/// Supported `SchemaConstraint.kind` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintKind {
    /// `Type.prop` values are unique among items of that type.
    Unique,
    /// `Type.prop` must be present.
    Required,
    /// `Type.prop` is one of `params.values`.
    Enum,
    /// `Type.prop` lies in `[params.min, params.max]` (numbers, or ISO dates as strings);
    /// `params.min_exclusive` / `params.max_exclusive` leave a bound out
    /// (`sh:minExclusive`), and `params.min_length` / `params.max_length` bound the
    /// number of characters (`sh:minLength`).
    Range,
    /// `Type.prop` matches the regular expression `params.pattern`, with the SHACL
    /// `params.flags` (`i`, `m`, `s`, `x`, `q`) when given.
    Pattern,
    /// Relation `target` follows `params.cardinality`.
    Cardinality,
    /// Relation `target` never links an entity to itself.
    Irreflexive,
    /// Every entity is related to itself by relation `target`.
    Reflexive,
    /// Every member of class `target` has a self edge in `params.relation`.
    SelfRelation,
    /// A self edge in `params.relation` implies membership in class `target`.
    SelfRev,
    /// Entities of type `target` have `params.min..=params.max` edges of `params.relation`
    /// (`params.direction`: `out` (default) or `in`).
    RelationCount,
    /// The entities of type `target` named in `params.members` are all different
    /// (`owl:AllDifferent`): never merged, and no entity carries two of the names.
    DifferentFrom,
    /// Relation `target` is implied by the chain `params.chain` (`p1 ∘ … ∘ pk ⊑ target`,
    /// `owl:propertyChainAxiom`). Implied edges are never added to the output; they are
    /// only checked against `target`'s own rules.
    PropertyChain,
    /// Relation `target` never links `x` to `y` and `y` to `x` at the same time, nor an
    /// entity to itself (`owl:AsymmetricProperty`).
    Asymmetric,
    /// Relation `target` holds both ways: `x -> y` means `y -> x` (`owl:SymmetricProperty`).
    /// Not passed down to sub-relations (OWL does not), and the reverse edge is never
    /// added to the output: downstream reasoners infer it.
    Symmetric,
    /// Relation `target` chains: `x -> y` and `y -> z` mean `x -> z`
    /// (`owl:TransitiveProperty`). Not passed down to sub-relations, and implied edges are
    /// never added to the output.
    Transitive,
    /// Relation `target` is the inverse of relation `params.relation`: `x target y` means
    /// `y relation x` and back (`owl:inverseOf`). Stated once, it holds both ways; inverse
    /// edges are never added to the output.
    InverseOf,
    /// `Type.prop` is less than `Type.<params.other>` on the same item (`sh:lessThan`), or
    /// less than or equal to it when `params.or_equals` is true (`sh:lessThanOrEquals`).
    /// Numbers and ISO dates / date-times compare as values, other values as text, and two
    /// values that cannot be compared break the rule, as in SPARQL and Meta Ontology Lean.
    LessThan,
}

impl ConstraintKind {
    pub const NAMES: [&'static str; 18] = [
        "unique",
        "required",
        "enum",
        "range",
        "pattern",
        "cardinality",
        "irreflexive",
        "reflexive",
        "self",
        "self_rev",
        "relation_count",
        "different_from",
        "property_chain",
        "asymmetric",
        "less_than",
        "symmetric",
        "transitive",
        "inverse_of",
    ];

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw.trim().to_lowercase().replace('-', "_").as_str() {
            "unique" => Self::Unique,
            "required" | "not_null" => Self::Required,
            "enum" | "one_of" => Self::Enum,
            "range" | "min_max" => Self::Range,
            "pattern" | "regex" => Self::Pattern,
            "cardinality" => Self::Cardinality,
            "irreflexive" | "no_self_loop" => Self::Irreflexive,
            "reflexive" => Self::Reflexive,
            "self" => Self::SelfRelation,
            "self_rev" => Self::SelfRev,
            "relation_count" | "min_relations" | "max_relations" => Self::RelationCount,
            "different_from" | "all_different" => Self::DifferentFrom,
            "property_chain" | "chain" => Self::PropertyChain,
            "asymmetric" => Self::Asymmetric,
            "symmetric" => Self::Symmetric,
            "transitive" => Self::Transitive,
            "inverse_of" | "inverse" | "inverseof" | "inverse_relation" => Self::InverseOf,
            "less_than" | "less_than_or_equals" | "lessthan" => Self::LessThan,
            _ => return None,
        })
    }
}

impl SchemaConstraint {
    /// `Type.prop` -> (`Type`, Some(`prop`)); `Type` -> (`Type`, None).
    pub fn split_target(&self) -> (&str, Option<&str>) {
        match self.target.split_once('.') {
            Some((t, p)) if !p.trim().is_empty() => (t.trim(), Some(p.trim())),
            _ => (self.target.trim(), None),
        }
    }

    /// The names a `different_from` constraint keeps apart.
    pub fn members(&self) -> Vec<&str> {
        self.params
            .get("members")
            .and_then(Value::as_array)
            .map(|m| m.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    }

    /// The relation types of a `property_chain` constraint, in order.
    pub fn chain(&self) -> Vec<&str> {
        self.params
            .get("chain")
            .and_then(Value::as_array)
            .map(|m| m.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    }

    /// The constrained property: `params.property`, else the `.prop` part of the target.
    pub fn property(&self) -> Option<&str> {
        self.params
            .get("property")
            .and_then(Value::as_str)
            .or_else(|| self.split_target().1)
    }

    /// The relation of a `self` or `self_rev` constraint.
    pub(crate) fn self_relation(&self) -> Option<&str> {
        self.params
            .get("relation")
            .and_then(Value::as_str)
            .map(str::trim)
    }

    /// The other relation type of an `inverse_of` constraint (`params.relation`, or a bare
    /// string `params`).
    pub fn inverse_relation(&self) -> Option<&str> {
        self.params
            .get("relation")
            .and_then(Value::as_str)
            .or_else(|| self.params.as_str())
            .map(str::trim)
            .filter(|r| !r.is_empty())
    }

    /// The property a `less_than` constraint compares with (`params.other`).
    pub fn less_than_other(&self) -> Option<&str> {
        self.params
            .get("other")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|o| !o.is_empty())
    }

    /// True for a `less_than` constraint that lets the two values be equal
    /// (`sh:lessThanOrEquals`): `params.or_equals`, or the kind spelled
    /// `less_than_or_equals`.
    pub fn less_than_or_equals(&self) -> bool {
        self.params.get("or_equals").and_then(Value::as_bool) == Some(true)
            || self.kind.trim().to_lowercase().replace('-', "_") == "less_than_or_equals"
    }

    /// The properties a `unique` over several columns keeps unique together
    /// (`UNIQUE (a, b)`), in order; empty for any other constraint.
    pub fn properties(&self) -> Vec<&str> {
        self.params
            .get("properties")
            .and_then(Value::as_array)
            .map(|m| m.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    }
}

pub fn is_valid_property_type(t: &str) -> bool {
    if let Some(target) = t.strip_prefix("ref:") {
        return !target.trim().is_empty();
    }
    matches!(
        t.to_lowercase().as_str(),
        "string"
            | "text"
            | "integer"
            | "int"
            | "number"
            | "float"
            | "boolean"
            | "bool"
            | "date"
            | "datetime"
            | "array"
            | "object"
    )
}

/// Keys each level of a schema accepts.
const SCHEMA_KEYS: &[&str] = &[
    "entity_types",
    "relation_types",
    "constraints",
    "saved_queries",
];
const ENTITY_KEYS: &[&str] = &[
    "name",
    "description",
    "properties",
    "keys",
    "synonyms",
    "related_synonyms",
    "broad_synonyms",
    "narrow_synonyms",
    "label",
    "iri",
    "iri_source",
    "same_as",
    "subclass_of",
    "disjoint_with",
    "partition_key",
    "auto_ontology_mcp",
];
const RELATION_KEYS: &[&str] = &[
    "name",
    "description",
    "source",
    "target",
    "properties",
    "cardinality",
    "label",
    "iri",
    "iri_source",
    "same_as",
    "subclass_of",
    "disjoint_with",
    "key_columns",
    "key_name",
    "separator",
    "roles",
    "aliases",
];
const ROLE_KEYS: &[&str] = &["name", "type", "required", "multivalued", "min", "max"];
const PROPERTY_KEYS: &[&str] = &[
    "type",
    "required",
    "description",
    "enum_values",
    "unit",
    "aliases",
];
const CONSTRAINT_KEYS: &[&str] = &["kind", "target", "params"];

/// The known key `key` most likely misspells: one it abbreviates (`uniq` -> `unique`,
/// three characters or more), else one at most one edit away in a short key, one per
/// three characters of the shorter of the two otherwise (`enm` -> `enum`, `minimun` ->
/// `minimum`, but never `unit` for `enum`, `min` or `unique`).
fn closest<'a>(key: &str, known: &[&'a str]) -> Option<&'a str> {
    let n = key.chars().count();
    if n >= 3 {
        if let Some(k) = known
            .iter()
            .filter(|k| k.len() > key.len() && k.starts_with(key))
            .min_by_key(|k| k.len())
        {
            return Some(k);
        }
    }
    known
        .iter()
        .map(|k| (*k, strsim::damerau_levenshtein(key, k)))
        .filter(|(k, d)| *d <= 1.max(n.min(k.chars().count()) / 3))
        .min_by_key(|(_, d)| *d)
        .map(|(k, _)| k)
}

/// Every key of a raw schema (JSON or YAML as a [`Value`]) that the schema does not know,
/// as `entity_types[2] (Company).properties.status: unknown key 'enum_value' (did you mean
/// 'enum_values'?)`. Unknown keys would otherwise switch constraints off silently.
pub fn check_schema_keys(raw: &Value) -> std::result::Result<(), String> {
    let mut errs: Vec<String> = Vec::new();
    // Rule keys are compiled away by [`desugar_inline_rules`] before this check; they are
    // listed so a misspelled one is named (`enm` -> `enum`).
    let with = |a: &[&'static str], b: &[&'static str]| -> Vec<&'static str> {
        a.iter().chain(b).copied().collect()
    };
    let entity_keys = with(ENTITY_KEYS, inline::ENTITY_RULE_KEYS);
    let relation_keys = with(RELATION_KEYS, inline::RELATION_RULE_KEYS);
    let property_keys = with(PROPERTY_KEYS, inline::PROPERTY_RULE_KEYS);
    let mut check = |obj: &serde_json::Map<String, Value>, known: &[&str], at: &str| {
        for k in obj.keys() {
            if !known.contains(&k.as_str()) {
                let hint = closest(k, known)
                    .map(|c| format!(" (did you mean '{c}'?)"))
                    .unwrap_or_else(|| format!(" (known: {})", known.join(", ")));
                errs.push(format!("{at}: unknown key '{k}'{hint}"));
            }
        }
    };
    let Some(root) = raw.as_object() else {
        return Err("the schema must be a mapping with entity_types and relation_types".into());
    };
    check(root, SCHEMA_KEYS, "schema");
    for (list, known) in [
        ("entity_types", entity_keys.as_slice()),
        ("relation_types", relation_keys.as_slice()),
    ] {
        for (i, item) in root
            .get(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let name = obj.get("name").and_then(Value::as_str).unwrap_or("?");
            let at = format!("{list}[{i}] ({name})");
            check(obj, known, &at);
            for (pn, pd) in obj
                .get("properties")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                if let Some(pd) = pd.as_object() {
                    check(pd, &property_keys, &format!("{at}.properties.{pn}"));
                }
            }
            for (ri, role) in obj
                .get("roles")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                if let Some(role) = role.as_object() {
                    let rn = role.get("name").and_then(Value::as_str).unwrap_or("?");
                    check(role, ROLE_KEYS, &format!("{at}.roles[{ri}] ({rn})"));
                }
            }
        }
    }
    for (i, c) in root
        .get("constraints")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        if let Some(obj) = c.as_object() {
            check(obj, CONSTRAINT_KEYS, &format!("constraints[{i}]"));
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("; "))
    }
}

/// Removes the keys [`check_schema_keys`] would reject, for schemas a model wrote.
fn prune_unknown_keys(v: &mut Value) {
    let Some(root) = v.as_object_mut() else {
        return;
    };
    root.retain(|k, _| SCHEMA_KEYS.contains(&k.as_str()));
    for (list, known) in [
        ("entity_types", ENTITY_KEYS),
        ("relation_types", RELATION_KEYS),
    ] {
        for item in root
            .get_mut(list)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let Some(obj) = item.as_object_mut() else {
                continue;
            };
            obj.retain(|k, _| known.contains(&k.as_str()));
            if let Some(Value::Object(props)) = obj.get_mut("properties") {
                for pd in props.values_mut() {
                    if let Some(pd) = pd.as_object_mut() {
                        pd.retain(|k, _| PROPERTY_KEYS.contains(&k.as_str()));
                    }
                }
            }
            if let Some(Value::Array(roles)) = obj.get_mut("roles") {
                for role in roles.iter_mut() {
                    if let Some(role) = role.as_object_mut() {
                        role.retain(|k, _| ROLE_KEYS.contains(&k.as_str()));
                    }
                }
            }
        }
    }
    for c in root
        .get_mut("constraints")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(obj) = c.as_object_mut() {
            obj.retain(|k, _| CONSTRAINT_KEYS.contains(&k.as_str()));
        }
    }
}

/// `properties` in the canonical map form, from a list of `{name, type}` objects or a map whose
/// values are bare type strings. Entries without a usable name are dropped.
fn normalize_model_properties(props: Value) -> Value {
    let to_def = |d: Value| -> Value {
        match d {
            Value::String(t) => json!({ "type": t }),
            Value::Object(mut m) => {
                m.remove("name");
                if !m.get("type").is_some_and(Value::is_string) {
                    m.insert("type".into(), Value::String("string".into()));
                }
                Value::Object(m)
            }
            _ => json!({ "type": "string" }),
        }
    };
    match props {
        Value::Array(items) => Value::Object(
            items
                .into_iter()
                .filter_map(|it| match it {
                    Value::String(n) if !n.trim().is_empty() => {
                        Some((n, json!({"type": "string"})))
                    }
                    Value::Object(ref m) => {
                        let n = m.get("name").and_then(Value::as_str)?.to_string();
                        (!n.trim().is_empty()).then(|| (n, to_def(it)))
                    }
                    _ => None,
                })
                .collect(),
        ),
        Value::Object(m) => Value::Object(m.into_iter().map(|(k, d)| (k, to_def(d))).collect()),
        _ => Value::Object(Default::default()),
    }
}

/// Keys a `less_than` constraint's params take.
const LESS_THAN_KEYS: &[&str] = &["other", "or_equals", "property"];

/// Keys of a `range` constraint that bound a value; one of them must be present.
pub const RANGE_BOUNDS: [&str; 4] = ["min", "max", "min_length", "max_length"];

/// The regex of a `pattern` constraint's params: `pattern` with the SHACL / XPath `flags`
/// (`i` case-insensitive, `m` multi-line, `s` dot matches newline, `x` ignore whitespace,
/// `q` the pattern is plain text). `None` when there is no `pattern`.
pub fn constraint_pattern(params: &Value) -> Option<std::result::Result<regex::Regex, String>> {
    let pattern = params.get("pattern").and_then(Value::as_str)?;
    let flags = params.get("flags").and_then(Value::as_str).unwrap_or("");
    if let Some(bad) = flags.chars().find(|f| !"imsxq".contains(*f)) {
        return Some(Err(format!(
            "unsupported flag '{bad}' (use i, m, s, x or q)"
        )));
    }
    let body = if flags.contains('q') {
        regex::escape(pattern)
    } else {
        pattern.to_string()
    };
    let inline: String = flags.chars().filter(|f| "imsx".contains(*f)).collect();
    let full = if inline.is_empty() {
        body
    } else {
        format!("(?{inline}){body}")
    };
    Some(compile_schema_pattern(&full).map_err(|e| e.to_string()))
}

/// Compiles a schema `pattern` constraint regex, normalizing Perl/AOM Unicode property
/// caret negation (`\p{^...}` -> `\P{...}`, `\P{^...}` -> `\p{...}`) via XOR so both
/// Rust's `regex` engine and `auto-ontology-mcp`'s `rust_regex.py` agree.
pub fn compile_schema_pattern(pattern: &str) -> std::result::Result<regex::Regex, regex::Error> {
    let mut normalized = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek().copied() {
                Some('\\') => {
                    chars.next();
                    normalized.push_str("\\\\");
                }
                Some(kind @ ('p' | 'P')) => {
                    chars.next();
                    let mut rest = chars.clone();
                    if rest.next() == Some('{') && rest.next() == Some('^') {
                        chars.next(); // '{'
                        chars.next(); // '^'
                        let flipped = if kind == 'p' { 'P' } else { 'p' };
                        normalized.push('\\');
                        normalized.push(flipped);
                        normalized.push('{');
                    } else {
                        normalized.push('\\');
                        normalized.push(kind);
                    }
                }
                Some(other) => {
                    chars.next();
                    normalized.push('\\');
                    normalized.push(other);
                }
                None => normalized.push('\\'),
            }
        } else {
            normalized.push(c);
        }
    }
    regex::Regex::new(&normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closest_names_rule_keys_and_never_unit_for_short_ones() {
        let keys: Vec<&str> = PROPERTY_KEYS
            .iter()
            .chain(inline::PROPERTY_RULE_KEYS)
            .copied()
            .collect();
        assert_eq!(closest("enm", &keys), Some("enum"));
        assert_eq!(closest("minimun", &keys), Some("minimum"));
        assert_eq!(closest("uniq", &keys), Some("unique"));
        assert_eq!(closest("enum_value", &keys), Some("enum_values"));
        assert_eq!(closest("unti", &keys), Some("unit"));
        for k in ["enum", "min", "unique", "max"] {
            assert_ne!(closest(k, PROPERTY_KEYS), Some("unit"), "{k}");
        }
        assert_eq!(closest("cardinalty", RELATION_KEYS), Some("cardinality"));
    }

    #[test]
    fn relation_subclass_validation_and_inherited_cardinality() {
        // Unknown parent rejected
        let bad_unknown: OntologySchema = serde_json::from_value(json!({
            "entity_types": [{"name": "Person"}],
            "relation_types": [
                {"name": "HAS_MOTHER", "source": "Person", "target": "Person", "subclass_of": "HAS_PARENT"}
            ]
        }))
        .unwrap();
        assert!(matches!(
            bad_unknown.validate(),
            Err(EngineError::InvalidSchema(ref m)) if m.contains("HAS_PARENT")
        ));

        // Cyclic subclass_of rejected
        let bad_cycle: OntologySchema = serde_json::from_value(json!({
            "entity_types": [{"name": "Person"}],
            "relation_types": [
                {"name": "A", "source": "Person", "target": "Person", "subclass_of": "B"},
                {"name": "B", "source": "Person", "target": "Person", "subclass_of": "A"}
            ]
        }))
        .unwrap();
        assert!(matches!(
            bad_cycle.validate(),
            Err(EngineError::InvalidSchema(ref m)) if m.contains("ancestor")
        ));

        // Inherited and combined cardinality: many_to_one (parent) + one_to_many (child) => one_to_one
        let ok: OntologySchema = serde_json::from_value(json!({
            "entity_types": [{"name": "Person"}],
            "relation_types": [
                {"name": "HAS_PARENT", "source": "Person", "target": "Person", "cardinality": "many_to_one"},
                {"name": "HAS_MOTHER", "source": "Person", "target": "Person", "subclass_of": "HAS_PARENT"},
                {"name": "HAS_ONLY_MOTHER", "source": "Person", "target": "Person", "subclass_of": "HAS_MOTHER", "cardinality": "one_to_many"}
            ]
        }))
        .unwrap();
        ok.validate().unwrap();
        assert!(ok.is_sub_relation("HAS_ONLY_MOTHER", "HAS_PARENT"));
        assert!(ok.is_sub_relation("HAS_MOTHER", "HAS_PARENT"));
        assert!(!ok.is_sub_relation("HAS_PARENT", "HAS_MOTHER"));
        assert_eq!(
            ok.cardinality_of("HAS_MOTHER"),
            Some(Cardinality::ManyToOne)
        );
        assert_eq!(
            ok.cardinality_of("HAS_ONLY_MOTHER"),
            Some(Cardinality::OneToOne)
        );
    }

    #[test]
    fn relation_count_contradictions_rejected() {
        // min > max
        let bad_bounds: OntologySchema = serde_json::from_value(json!({
            "entity_types": [{"name": "Person"}],
            "relation_types": [
                {"name": "KNOWS", "source": "Person", "target": "Person"}
            ],
            "constraints": [
                {"kind": "relation_count", "target": "Person", "params": {"relation": "KNOWS", "min": 3, "max": 2}}
            ]
        }))
        .unwrap();
        assert!(matches!(
            bad_bounds.validate(),
            Err(EngineError::InvalidSchema(_))
        ));

        // Outgoing min > 1 conflicts with inherited many_to_one
        let bad_out: OntologySchema = serde_json::from_value(json!({
            "entity_types": [{"name": "Person"}],
            "relation_types": [
                {"name": "HAS_PARENT", "source": "Person", "target": "Person", "cardinality": "many_to_one"},
                {"name": "HAS_MOTHER", "source": "Person", "target": "Person", "subclass_of": "HAS_PARENT"}
            ],
            "constraints": [
                {"kind": "relation_count", "target": "Person", "params": {"relation": "HAS_MOTHER", "min": 2}}
            ]
        }))
        .unwrap();
        assert!(matches!(
            bad_out.validate(),
            Err(EngineError::InvalidSchema(ref m)) if m.contains("conflicts")
        ));

        // Incoming min > 1 conflicts with one_to_many
        let bad_in: OntologySchema = serde_json::from_value(json!({
            "entity_types": [{"name": "Person"}],
            "relation_types": [
                {"name": "OWNS", "source": "Person", "target": "Person", "cardinality": "one_to_many"}
            ],
            "constraints": [
                {"kind": "relation_count", "target": "Person", "params": {"relation": "OWNS", "direction": "in", "min": 2}}
            ]
        }))
        .unwrap();
        assert!(matches!(
            bad_in.validate(),
            Err(EngineError::InvalidSchema(ref m)) if m.contains("conflicts")
        ));

        // Outgoing min > 1 on one_to_many is valid (single_source, not single_target)
        let ok_out: OntologySchema = serde_json::from_value(json!({
            "entity_types": [{"name": "Person"}],
            "relation_types": [
                {"name": "OWNS", "source": "Person", "target": "Person", "cardinality": "one_to_many"}
            ],
            "constraints": [
                {"kind": "relation_count", "target": "Person", "params": {"relation": "OWNS", "min": 2}}
            ]
        }))
        .unwrap();
        ok_out.validate().unwrap();
    }

    #[test]
    fn cardinality_parses_functional_aliases() {
        for alias in [
            "functional",
            "Functional",
            "single",
            "single_valued",
            "single-valued",
            "single valued",
        ] {
            assert_eq!(
                Cardinality::parse(alias),
                Some(Cardinality::ManyToOne),
                "expected ManyToOne for alias {alias:?}"
            );
        }
        let s: OntologySchema = serde_json::from_value(json!({
            "entity_types": [{"name": "Person"}, {"name": "Company"}],
            "relation_types": [
                {"name": "WORKS_FOR", "source": "Person", "target": "Company", "cardinality": "functional"},
                {"name": "PRIMARY_OFFICE", "source": "Person", "target": "Company", "cardinality": "single_valued"}
            ]
        }))
        .unwrap();
        s.validate().unwrap();
        assert_eq!(s.cardinality_of("WORKS_FOR"), Some(Cardinality::ManyToOne));
        assert_eq!(
            s.cardinality_of("PRIMARY_OFFICE"),
            Some(Cardinality::ManyToOne)
        );
    }

    #[test]
    fn relation_property_inheritance_and_ancestor_endpoints() {
        let mut s: OntologySchema = serde_json::from_value(json!({
            "entity_types": [
                {"name": "Person"},
                {"name": "Manager", "subclass_of": "Person"},
                {"name": "Company"}
            ],
            "relation_types": [
                {
                    "name": "REPORTS_TO",
                    "source": "Person",
                    "target": "Manager",
                    "properties": {
                        "since": {"type": "date", "required": true},
                        "scope": {"type": "string", "description": "parent scope"}
                    }
                },
                {
                    "name": "DIRECTLY_REPORTS_TO",
                    "source": "*",
                    "target": "*",
                    "subclass_of": "REPORTS_TO",
                    "properties": {
                        "scope": {"type": "string", "description": "child scope"},
                        "cadence": {"type": "string"}
                    }
                }
            ]
        }))
        .unwrap();
        s.validate().unwrap();
        s.expand_inheritance();

        let child = s
            .relation_types
            .iter()
            .find(|r| r.name == "DIRECTLY_REPORTS_TO")
            .unwrap();
        // Explicit source/target are preserved verbatim for property_graph output.
        assert_eq!(child.source, "*");
        assert_eq!(child.target, "*");
        // Parent property inherited, child property override wins.
        assert!(child.properties.contains_key("since"));
        assert!(child.properties["since"].required);
        assert_eq!(
            child.properties["scope"].description.as_deref(),
            Some("child scope")
        );
        assert!(child.properties.contains_key("cadence"));

        // Ancestor endpoint checks enforce parent's Person -> Manager.
        assert_eq!(
            s.relation_source_types("DIRECTLY_REPORTS_TO"),
            vec!["Person"]
        );
        assert_eq!(
            s.relation_target_types("DIRECTLY_REPORTS_TO"),
            vec!["Manager"]
        );
        assert!(s.relation_endpoints_match("DIRECTLY_REPORTS_TO", "Person", "Manager"));
        assert!(s.relation_endpoints_match("DIRECTLY_REPORTS_TO", "Manager", "Manager"));
        assert!(!s.relation_endpoints_match("DIRECTLY_REPORTS_TO", "Person", "Company"));
        assert!(!s.relation_endpoints_match("DIRECTLY_REPORTS_TO", "Company", "Manager"));
    }

    fn kin_schema(extra: Value) -> OntologySchema {
        let mut v = json!({
            "entity_types": [{"name": "Person"}],
            "relation_types": [
                {"name": "HAS_PARENT", "source": "Person", "target": "Person", "disjoint_with": ["HAS_SPOUSE"]},
                {"name": "HAS_MOTHER", "source": "Person", "target": "Person", "subclass_of": "HAS_PARENT"},
                {"name": "HAS_SPOUSE", "source": "Person", "target": "Person"},
                {"name": "HAS_WIFE", "source": "Person", "target": "Person", "subclass_of": "HAS_SPOUSE"},
                {"name": "HAS_BROTHER", "source": "Person", "target": "Person"},
                {"name": "HAS_UNCLE", "source": "Person", "target": "Person"}
            ]
        });
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn relation_disjointness_is_symmetric_and_inherited() {
        let s = kin_schema(json!({}));
        s.validate().unwrap();
        assert!(s.are_relations_disjoint("HAS_PARENT", "HAS_SPOUSE"));
        assert!(s.are_relations_disjoint("HAS_SPOUSE", "HAS_PARENT"));
        // Inherited on both sides through `subclass_of`.
        assert!(s.are_relations_disjoint("HAS_MOTHER", "HAS_WIFE"));
        assert!(s.are_relations_disjoint("HAS_WIFE", "HAS_MOTHER"));
        assert!(!s.are_relations_disjoint("HAS_PARENT", "HAS_BROTHER"));
        assert!(!s.are_relations_disjoint("HAS_PARENT", "HAS_MOTHER"));
        // The key is accepted by the key check and kept by the model-schema pruner.
        let raw = serde_json::to_value(&s).unwrap();
        check_schema_keys(&raw).unwrap();
        let mut pruned = raw.clone();
        prune_unknown_keys(&mut pruned);
        assert_eq!(pruned, raw);
        // Empty `disjoint_with` is left out of the serialized relation type.
        assert!(raw["relation_types"][2].get("disjoint_with").is_none());
    }

    #[test]
    fn relation_disjoint_with_must_name_another_unrelated_relation() {
        for (bad, why) in [
            (json!(["GHOST"]), "not a relation type"),
            (json!(["HAS_PARENT"]), "itself"),
            (json!(["HAS_MOTHER"]), "sub-relation or parent"),
        ] {
            let mut s = kin_schema(json!({}));
            s.relation_types[0].disjoint_with = serde_json::from_value(bad).unwrap();
            let err = s.validate().unwrap_err().to_string();
            assert!(err.contains(why), "{err}");
        }
        let mut s = kin_schema(json!({}));
        s.relation_types[1].disjoint_with = vec!["HAS_PARENT".into()];
        assert!(
            s.validate().is_err(),
            "a sub-relation disjoint with its parent"
        );
    }

    #[test]
    fn symmetric_transitive_and_inverse_of_parse_validate_and_pair_once() {
        for (raw, want) in [
            ("symmetric", ConstraintKind::Symmetric),
            ("Transitive", ConstraintKind::Transitive),
            ("inverse_of", ConstraintKind::InverseOf),
            ("inverse", ConstraintKind::InverseOf),
            ("inverseOf", ConstraintKind::InverseOf),
        ] {
            assert_eq!(ConstraintKind::parse(raw), Some(want), "{raw}");
        }
        for n in ["symmetric", "transitive", "inverse_of"] {
            assert!(ConstraintKind::NAMES.contains(&n));
        }
        let s: OntologySchema = serde_json::from_value(json!({
            "entity_types": [{"name": "Person"}],
            "relation_types": [
                {"name": "HAS_PARENT", "source": "Person", "target": "Person"},
                {"name": "HAS_CHILD", "source": "Person", "target": "Person"},
                {"name": "KNOWS", "source": "Person", "target": "Person"}
            ],
            "constraints": [
                {"kind": "inverse", "target": "HAS_CHILD", "params": {"relation": "HAS_PARENT"}},
                {"kind": "inverse_of", "target": "HAS_PARENT", "params": {"relation": "HAS_CHILD"}},
                {"kind": "symmetric", "target": "KNOWS"}
            ]
        }))
        .unwrap();
        s.validate().unwrap();
        assert_eq!(s.inverse_pairs(), [("HAS_CHILD", "HAS_PARENT")]);
        assert_eq!(s.inverses_of("HAS_PARENT"), ["HAS_CHILD"]);
        assert!(s.relation_is("KNOWS", ConstraintKind::Symmetric));
        assert!(s.relation_rule_warnings().is_empty());
    }

    #[test]
    fn property_chain_and_asymmetric_constraints_validate() {
        let ok = kin_schema(json!({"constraints": [
            {"kind": "property_chain", "target": "HAS_UNCLE", "params": {"chain": ["HAS_PARENT", "HAS_BROTHER"]}},
            {"kind": "property_chain", "target": "HAS_UNCLE", "params": {"chain": ["HAS_PARENT", "HAS_PARENT", "HAS_BROTHER"]}},
            {"kind": "asymmetric", "target": "HAS_PARENT"}
        ]}));
        ok.validate().unwrap();
        assert_eq!(
            ok.constraints[1].chain(),
            ["HAS_PARENT", "HAS_PARENT", "HAS_BROTHER"]
        );
        assert!(ok.relation_has_constraint("HAS_MOTHER", ConstraintKind::Asymmetric));
        assert!(!ok.relation_has_constraint("HAS_SPOUSE", ConstraintKind::Asymmetric));
        assert_eq!(
            ConstraintKind::parse("property-chain"),
            Some(ConstraintKind::PropertyChain)
        );
        assert_eq!(
            ConstraintKind::parse("Asymmetric"),
            Some(ConstraintKind::Asymmetric)
        );
        assert!(ConstraintKind::NAMES.contains(&"property_chain"));
        assert!(ConstraintKind::NAMES.contains(&"asymmetric"));
        assert!(ConstraintKind::NAMES.contains(&"less_than"));
        assert_eq!(
            ConstraintKind::parse("less-than-or-equals"),
            Some(ConstraintKind::LessThan)
        );

        for (c, why) in [
            (
                json!({"kind": "property_chain", "target": "HAS_UNCLE", "params": {"chain": ["HAS_PARENT"]}}),
                "at least two",
            ),
            (
                json!({"kind": "property_chain", "target": "HAS_UNCLE"}),
                "at least two",
            ),
            (
                json!({"kind": "property_chain", "target": "HAS_UNCLE", "params": {"chain": ["HAS_PARENT", 3]}}),
                "at least two",
            ),
            (
                json!({"kind": "property_chain", "target": "HAS_UNCLE", "params": {"chain": ["HAS_PARENT", "GHOST"]}}),
                "GHOST",
            ),
            (
                json!({"kind": "property_chain", "target": "Person", "params": {"chain": ["HAS_PARENT", "HAS_BROTHER"]}}),
                "relation type",
            ),
            (
                json!({"kind": "asymmetric", "target": "Person"}),
                "relation type",
            ),
            (json!({"kind": "asymmetric", "target": "GHOST"}), "unknown"),
        ] {
            let s = kin_schema(json!({ "constraints": [c] }));
            let err = s.validate().unwrap_err().to_string();
            assert!(err.contains(why), "{err}");
        }
    }
}
