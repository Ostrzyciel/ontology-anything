//! Integration tests for `grounded_v5`:
//! 1. Pass-2 gleaning (`+E`, `+R`) recovers missed facts while blocking ungrounded hallucinations
//! 2. Pass-2 self-critic (`-E`, `-R`) removes false-positive entities & relations into `held`
//! 3. Deterministic adjacent Hangul compound-location coalescing without affecting comma-separated places
//! 4. Extended ontology closure (`WITHIN` transitivity + `LOCATED_IN` propagation + demonym-country co-projection)
//! 5. Strict relation locality blocks unsupported long-range links (>2 sentences apart)

use async_trait::async_trait;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::error::Result;
use ontology_engine::ir::Modality;
use ontology_engine::pipeline::grounded_v5::{GroundedV5Config, GroundedV5Strategy};
use ontology_engine::provider::{
    CompletionRequest, CompletionResponse, ModelProvider, ProviderCapabilities,
};
use ontology_engine::schema::{
    EntityTypeDef, ExtractionOptions, OntologySchema, OutputFormat, PropertyDef, RelationTypeDef,
    SchemaMode,
};

struct SequencedProvider {
    responses: Mutex<Vec<String>>,
}

impl SequencedProvider {
    fn new(mut responses: Vec<&str>) -> Self {
        responses.reverse();
        Self {
            responses: Mutex::new(responses.into_iter().map(str::to_string).collect()),
        }
    }
}

#[async_trait]
impl ModelProvider for SequencedProvider {
    fn name(&self) -> &str {
        "mock_v5"
    }

    fn capabilities(&self, _model: Option<&str>) -> ProviderCapabilities {
        ProviderCapabilities {
            vision: true,
            audio: true,
            structured_output: true,
        }
    }

    fn default_model_for(&self, _modality: Modality) -> String {
        "google/gemini-3-flash-preview".to_string()
    }

    async fn complete(&self, _req: CompletionRequest) -> Result<CompletionResponse> {
        let content = self
            .responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| "OK\n".to_string());
        Ok(CompletionResponse {
            truncated: false,
            content,
            model_used: "google/gemini-3-flash-preview".to_string(),
            prompt_tokens: 120,
            cached_tokens: 0,
            completion_tokens: 45,
            reported_cost_usd: None,
        })
    }
}

fn open_schema() -> OntologySchema {
    let mut name_prop = BTreeMap::new();
    name_prop.insert(
        "name".to_string(),
        PropertyDef {
            prop_type: "string".to_string(),
            required: true,
            description: None,
            enum_values: None,
            unit: None,
            aliases: Vec::new(),
        },
    );
    OntologySchema {
        entity_types: vec![
            EntityTypeDef {
                iri: None,
                iri_source: None,
                same_as: Vec::new(),
                subclass_of: None,
                name: "Person".into(),
                description: Some("A named person".into()),
                properties: name_prop.clone(),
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
                name: "Organization".into(),
                description: Some("A named company, institution, or team".into()),
                properties: name_prop.clone(),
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
                properties: name_prop,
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
                name: "LOCATED_IN".into(),
                description: None,
                source: "Organization".into(),
                target: "Location".into(),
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
                name: "WITHIN".into(),
                description: None,
                source: "Location".into(),
                target: "Location".into(),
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
                description: None,
                source: "Person".into(),
                target: "Location".into(),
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
                name: "WORKS_FOR".into(),
                description: None,
                source: "Person".into(),
                target: "Organization".into(),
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

#[tokio::test]
async fn v5_pass2_gleans_missed_facts_prunes_false_positives_and_applies_closure() {
    let text = "Jan de Vries is a Dutch athlete from Amsterdam, North Holland, Netherlands. He works for Acme Corp in Amsterdam.";
    // Pass 1 misses `Dutch`, misclassifies `athlete` as Organization, and adds a wrong WORKS_FOR.
    let pass1 = "\
        E|e1|Person|Jan de Vries|s1\n\
        E|e2|Organization|athlete|s1\n\
        E|e3|Location|Amsterdam|s1,s2\n\
        E|e4|Location|North Holland|s1\n\
        E|e5|Location|Netherlands|s1\n\
        E|e6|Organization|Acme Corp|s2\n\
        R|WORKS_FOR|e1|e2|s1\n\
        R|WITHIN|e3|e4|s1\n\
        R|WITHIN|e4|e5|s1\n\
        R|LOCATED_IN|e6|e3|s2\n";
    // Pass 2 removes `athlete` (E2) and bogus relation (R1), adds `Dutch`, `CITIZEN_OF`, and a hallucinated entity.
    let pass2 = "\
        -E|E2\n\
        -R|R1\n\
        +E|n1|Location|Dutch|s1\n\
        +E|n2|Person|Hallucinated Person|s1\n\
        +R|CITIZEN_OF|E1|E5|s1\n\
        +R|WORKS_FOR|E1|E6|s1,s2\n";

    let mut cfg = EngineConfig::default();
    cfg.cache.max_entries = 0;
    let engine = Arc::new(OntologyEngine::new(cfg).unwrap());
    engine.register_provider(Arc::new(SequencedProvider::new(vec![pass1, pass2])), true);
    engine.register_strategy(Arc::new(GroundedV5Strategy::new(GroundedV5Config {
        enable_symbolic_fast_path: false,
        ..GroundedV5Config::default()
    })));

    let opts = ExtractionOptions {
        schema_mode: SchemaMode::Strict,
        output_format: OutputFormat::PropertyGraph,
        extraction_strategy: "grounded_v5".to_string(),
        ontology_schema: Some(open_schema()),
        ..ExtractionOptions::default()
    };
    let out = engine
        .extract_sync(
            text.as_bytes(),
            "bio.txt".into(),
            Some("text/plain".into()),
            opts,
        )
        .await
        .unwrap();

    assert_eq!(out["meta"]["extraction_strategy"], "grounded_v5");
    assert_eq!(out["meta"]["ai_calls"], 2);

    let ents = out["entities"].as_array().unwrap();
    let names: Vec<&str> = ents
        .iter()
        .map(|e| e["properties"]["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Jan de Vries"));
    assert!(
        names.contains(&"Dutch"),
        "Pass-2 gleaned demonym should be present: {names:?}"
    );
    assert!(
        !names.contains(&"athlete"),
        "Pass-2 critic should have removed false-positive entity"
    );
    assert!(
        !names.contains(&"Hallucinated Person"),
        "Ungrounded Pass-2 addition must be held"
    );

    let by_id: BTreeMap<&str, &str> = ents
        .iter()
        .map(|e| {
            (
                e["id"].as_str().unwrap(),
                e["properties"]["name"].as_str().unwrap(),
            )
        })
        .collect();
    let rels: Vec<(&str, &str, &str)> = out["relations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["type"].as_str().unwrap(),
                by_id[r["source_id"].as_str().unwrap()],
                by_id[r["target_id"].as_str().unwrap()],
            )
        })
        .collect();

    assert!(rels.contains(&("WORKS_FOR", "Jan de Vries", "Acme Corp")));
    assert!(rels.contains(&("CITIZEN_OF", "Jan de Vries", "Netherlands")));
    // Demonym-country co-projection from closure_v5:
    assert!(
        rels.contains(&("CITIZEN_OF", "Jan de Vries", "Dutch")),
        "missing demonym projection: {rels:?}"
    );
    // Transitive WITHIN & compositional LOCATED_IN:
    assert!(
        rels.contains(&("WITHIN", "Amsterdam", "Netherlands")),
        "missing transitive WITHIN: {rels:?}"
    );
    assert!(
        rels.contains(&("LOCATED_IN", "Acme Corp", "Netherlands")),
        "missing propagated LOCATED_IN: {rels:?}"
    );
    // Held facts record both the critic removal and the hallucinated addition:
    let held = out["held"].as_array().unwrap();
    assert!(held
        .iter()
        .any(|h| h["name"] == "athlete" && h["reason"] == "low_agreement"));
    assert!(held
        .iter()
        .any(|h| h["name"] == "Hallucinated Person" && h["reason"] == "evidence_not_found"));
}

#[tokio::test]
async fn v5_coalesces_adjacent_hangul_locations_and_blocks_distant_relations() {
    let text = "\
        경기 수원시 팔달구 매교동에서 박씨가 출발했다.\n\
        둘째 문장에는 별다른 내용이 없다.\n\
        셋째 문장도 무관하다.\n\
        넷째 문장도 무관하다.\n\
        다섯째 문장에서 Acme Corp가 언급된다.";
    let pass1 = "\
        E|e1|Location|경기|s1\n\
        E|e2|Location|수원시|s1\n\
        E|e3|Location|팔달구|s1\n\
        E|e4|Location|매교동|s1\n\
        E|e5|Person|박씨|s1\n\
        E|e6|Organization|Acme Corp|s5\n\
        R|WORKS_FOR|e5|e6|s1,s5\n";
    let pass2 = "OK\n";

    let mut cfg = EngineConfig::default();
    cfg.cache.max_entries = 0;
    let engine = Arc::new(OntologyEngine::new(cfg).unwrap());
    engine.register_provider(Arc::new(SequencedProvider::new(vec![pass1, pass2])), true);
    engine.register_strategy(Arc::new(GroundedV5Strategy::new(GroundedV5Config {
        enable_symbolic_fast_path: false,
        ..GroundedV5Config::default()
    })));

    let opts = ExtractionOptions {
        schema_mode: SchemaMode::Strict,
        output_format: OutputFormat::PropertyGraph,
        extraction_strategy: "grounded_v5".to_string(),
        ontology_schema: Some(open_schema()),
        ..ExtractionOptions::default()
    };
    let out = engine
        .extract_sync(
            text.as_bytes(),
            "ko.txt".into(),
            Some("text/plain".into()),
            opts,
        )
        .await
        .unwrap();

    let ents = out["entities"].as_array().unwrap();
    let names: Vec<&str> = ents
        .iter()
        .map(|e| e["properties"]["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"경기 수원시 팔달구 매교동"),
        "expected coalesced Hangul compound location, got: {names:?}"
    );
    assert!(
        !names.contains(&"경기"),
        "sub-location should be absorbed: {names:?}"
    );
    assert!(
        names.contains(&"박"),
        "honorific '박씨' should canonicalize to '박': {names:?}"
    );

    // Distant relation (s1 -> s5, 4 sentences apart) must be blocked by strict_relation_locality.
    let rels = out["relations"].as_array().unwrap();
    assert!(
        rels.is_empty(),
        "expected distant s1->s5 relation to be held, got: {rels:?}"
    );
}
