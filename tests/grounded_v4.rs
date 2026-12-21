//! Integration tests for `grounded_v4`:
//! 1. Resilient compact v4 parser (merged IDs, grounded aliases)
//! 2. Korean Person honorific canonicalization (`박씨` -> `박`, `김모` -> `김`)
//! 3. Bridged-span recovery (`Wilfried Schneider` -> `Wilfried "Willi" Schneider`)
//! 4. Alias- and coreference-aware cross-sentence relation verification + unrelated sentence guard
//! 5. Deterministic transitive & compositional ontology graph closure (`WITHIN` + `LOCATED_IN`)

use async_trait::async_trait;
use std::collections::BTreeMap;
use std::sync::Arc;

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::error::Result;
use ontology_engine::ir::Modality;
use ontology_engine::pipeline::grounded_v4::{GroundedV4Config, GroundedV4Strategy};
use ontology_engine::provider::{
    CompletionRequest, CompletionResponse, ModelProvider, ProviderCapabilities,
};
use ontology_engine::schema::{
    EntityTypeDef, ExtractionOptions, OntologySchema, OutputFormat, PropertyDef, RelationTypeDef,
    SchemaMode,
};

struct FixedResponseProvider {
    response: String,
}

#[async_trait]
impl ModelProvider for FixedResponseProvider {
    fn name(&self) -> &str {
        "mock_v4"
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
        Ok(CompletionResponse {
            truncated: false,
            content: self.response.clone(),
            model_used: "google/gemini-3-flash-preview".to_string(),
            prompt_tokens: 100,
            cached_tokens: 0,
            completion_tokens: 50,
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
                description: None,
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
                description: None,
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
                description: None,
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
                name: "EDUCATED_AT".into(),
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
            RelationTypeDef {
                aliases: Vec::new(),
                roles: Default::default(),
                iri: None,
                iri_source: None,
                same_as: Vec::new(),
                subclass_of: None,
                disjoint_with: Vec::new(),
                name: "BORN_IN".into(),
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
async fn v4_handles_bridged_spans_coref_relations_and_graph_closure() {
    let text = "\
        Wilfried \"Willi\" Schneider was born in Mediaș.\n\
        He later studied at Acme University in Vancouver, British Columbia, Canada.\n\
        Schneider is a well-known coach.";
    let mock_resp = "\
        E|e1|Person|Wilfried Schneider|s1,s2,s3|alias=Schneider;He\n\
        E2|Location|Mediaș|s1\n\
        E|e3|Organization|Acme University|s2\n\
        E|e4|Location|Vancouver|s2\n\
        E|e5|Location|British Columbia|s2\n\
        E|e6|Location|Canada|s2\n\
        R|BORN_IN|e1|E2|s1\n\
        R|EDUCATED_AT|e1|e3|s1,s2\n\
        R|LOCATED_IN|e3|e4|s2\n\
        R|WITHIN|e4|e5|s2\n\
        R|WITHIN|e5|e6|s2\n";

    let mut cfg = EngineConfig::default();
    cfg.cache.max_entries = 0;
    let engine = Arc::new(OntologyEngine::new(cfg).unwrap());
    engine.register_provider(
        Arc::new(FixedResponseProvider {
            response: mock_resp.to_string(),
        }),
        true,
    );
    engine.register_strategy(Arc::new(GroundedV4Strategy::new(GroundedV4Config {
        enable_symbolic_fast_path: false,
        ..GroundedV4Config::default()
    })));

    let opts = ExtractionOptions {
        source_tags: Default::default(),
        verifier: Default::default(),
        base_iri: None,
        schema_mode: SchemaMode::Strict,
        output_format: OutputFormat::PropertyGraph,
        extraction_strategy: "grounded_v4".to_string(),
        provider: None,
        ontology_schema: Some(open_schema()),
        source_title: Some("coref_closure_test".into()),
        source_author: None,
        pin_models: false,
        known_entities: Vec::new(),
        schema_warnings: Vec::new(),
        check_direction: false,
        ..Default::default()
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

    assert_eq!(out["meta"]["extraction_strategy"], "grounded_v4");

    let ents = out["entities"].as_array().unwrap();
    // Bridged span recovers the verbatim source surface `Wilfried "Willi" Schneider`
    let person = ents
        .iter()
        .find(|e| e["type"] == "Person")
        .expect("Person entity should be recovered via bridged span");
    assert_eq!(person["properties"]["name"], "Wilfried \"Willi\" Schneider");
    // Pronoun `He` must be filtered out of aliases while grounded `Schneider` is kept
    let aliases: Vec<&str> = person["aliases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(aliases.contains(&"Schneider"));
    assert!(!aliases.contains(&"He"));

    // Merged-ID `E2|Location|Mediaș|s1` must be parsed and grounded
    assert!(ents
        .iter()
        .any(|e| e["type"] == "Location" && e["properties"]["name"] == "Mediaș"));

    // Build relation triples by (type, src_name, dst_name)
    let id_to_name: BTreeMap<&str, &str> = ents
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
                id_to_name[r["source_id"].as_str().unwrap()],
                id_to_name[r["target_id"].as_str().unwrap()],
            )
        })
        .collect();

    // Direct + pronominal coref relations
    assert!(rels.contains(&("BORN_IN", "Wilfried \"Willi\" Schneider", "Mediaș")));
    assert!(rels.contains(&(
        "EDUCATED_AT",
        "Wilfried \"Willi\" Schneider",
        "Acme University"
    )));
    // Deterministic transitive & compositional closure:
    assert!(rels.contains(&("WITHIN", "Vancouver", "Canada")));
    assert!(rels.contains(&("LOCATED_IN", "Acme University", "British Columbia")));
    assert!(rels.contains(&("LOCATED_IN", "Acme University", "Canada")));
}

#[tokio::test]
async fn v4_canonicalizes_korean_honorifics_and_blocks_unrelated_cross_sentence_links() {
    let text = "\
        도지원 배우가 드라마에 출연했다.\n\
        어제 날씨가 매우 맑았다.\n\
        서울 강남구 역삼동에 위치한 기획사에서 영업이사 김씨와 박모씨가 만났다.";
    let mock_resp = "\
        E|e1|Person|도지원|s1\n\
        E|e2|Organization|기획사|s3\n\
        E|e3|Person|김씨|s3\n\
        E|e4|Person|박모씨|s3\n\
        R|WORKS_FOR|e1|e2|s3\n";

    let mut cfg = EngineConfig::default();
    cfg.cache.max_entries = 0;
    let engine = Arc::new(OntologyEngine::new(cfg).unwrap());
    engine.register_provider(
        Arc::new(FixedResponseProvider {
            response: mock_resp.to_string(),
        }),
        true,
    );
    engine.register_strategy(Arc::new(GroundedV4Strategy::new(GroundedV4Config {
        enable_symbolic_fast_path: false,
        ..GroundedV4Config::default()
    })));

    let opts = ExtractionOptions {
        source_tags: Default::default(),
        verifier: Default::default(),
        base_iri: None,
        schema_mode: SchemaMode::Strict,
        output_format: OutputFormat::PropertyGraph,
        extraction_strategy: "grounded_v4".to_string(),
        provider: None,
        ontology_schema: Some(open_schema()),
        source_title: Some("ko_test".into()),
        source_author: None,
        pin_models: false,
        known_entities: Vec::new(),
        schema_warnings: Vec::new(),
        check_direction: false,
        ..Default::default()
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

    let names: Vec<&str> = out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["properties"]["name"].as_str())
        .collect();
    assert!(names.contains(&"도지원"));
    assert!(names.contains(&"김"));
    assert!(names.contains(&"박"));
    assert!(!names.contains(&"김씨"));
    assert!(!names.contains(&"박모씨"));

    // Cross-sentence relation `도지원 -> 기획사` with no coreference cue in s3 must be held
    assert!(out["relations"].as_array().unwrap().is_empty());
}

// ---------------------------------------------------------------------------------------
// OA-120: the default strategy (grounded_v17 on v4..v16) on a non-benchmark domain.
// ---------------------------------------------------------------------------------------

mod oa120 {
    use super::*;
    use ontology_engine::ir::{Entity, Relation};
    use ontology_engine::pipeline::schema_driven::is_tuned_profile;
    use ontology_engine::pipeline::validator::validate_graph;
    use ontology_engine::provider::mock::MockModelProvider;
    use ontology_engine::schema::ProviderOptions;
    use serde_json::{json, Value};
    use std::sync::Mutex;

    /// Clinical events: medical entities with enums, a one-to-one relation and constraints.
    fn clinic_schema() -> OntologySchema {
        serde_json::from_value(json!({
            "entity_types": [
                {"name": "Patient", "properties": {
                    "name": {"type": "string", "required": true},
                    "age": {"type": "integer"}}},
                {"name": "Drug", "description": "A medication",
                 "properties": {
                    "name": {"type": "string", "required": true},
                    "dose_mg": {"type": "number"}}},
                {"name": "Event", "description": "A clinical event such as a visit or an adverse reaction",
                 "properties": {
                    "name": {"type": "string", "required": true},
                    "severity": {"type": "string", "enum_values": ["mild", "moderate", "severe"]},
                    "date": {"type": "date"}}},
                {"name": "Chart", "properties": {"name": {"type": "string", "required": true},
                    "chart_no": {"type": "string", "required": true}}}
            ],
            "relation_types": [
                {"name": "PRESCRIBED", "source": "Patient", "target": "Drug",
                 "properties": {"daily": {"type": "boolean"}}},
                {"name": "EXPERIENCED", "source": "Patient", "target": "Event"},
                {"name": "CAUSED", "source": "Drug", "target": "Event"},
                {"name": "HAS_CHART", "source": "Patient", "target": "Chart", "cardinality": "one_to_one"}
            ],
            "constraints": [
                {"kind": "range", "target": "Patient.age", "params": {"min": 0, "max": 130}},
                {"kind": "unique", "target": "Chart.chart_no"}
            ]
        }))
        .unwrap()
    }

    const DOC_A: &str = "Jonas Berg, 67, was prescribed Warfarin 5 mg daily. \
        On 2024-02-11 Jonas Berg had a severe nosebleed caused by Warfarin. \
        Jonas Berg holds chart C-88.";
    const DOC_B: &str = "Mina Cho, age 300, takes Metformin 500 mg. \
        Mina Cho reported mild nausea after Metformin. Mina Cho holds chart C-91 and chart C-92.";

    fn reply(u: &str) -> String {
        let has = |s: &str| u.contains(s);
        let mut e = vec![];
        let mut r = vec![];
        if has("Jonas Berg") {
            e.push(json!({"id": "p", "type": "Patient", "name": "Jonas Berg", "properties": {"age": "67"}, "evidence": "Jonas Berg, 67"}));
            e.push(json!({"id": "d", "type": "Drug", "name": "Warfarin", "properties": {"dose_mg": "5 mg"}, "evidence": "Warfarin 5 mg"}));
            e.push(json!({"id": "ev", "type": "Event", "name": "nosebleed", "properties": {"severity": "Severe", "date": "2024-02-11"}, "evidence": "severe nosebleed"}));
            e.push(json!({"id": "c", "type": "Chart", "name": "chart C-88", "properties": {"chart_no": "C-88"}, "evidence": "chart C-88"}));
            e.push(
                json!({"id": "h", "type": "Hospital", "name": "St. Olav", "evidence": "St. Olav"}),
            );
            r.push(json!({"type": "PRESCRIBED", "source_id": "p", "target_id": "d", "properties": {"daily": "yes"}, "evidence": "prescribed Warfarin 5 mg daily"}));
            r.push(json!({"type": "EXPERIENCED", "source_id": "p", "target_id": "ev", "evidence": "had a severe nosebleed"}));
            r.push(json!({"type": "CAUSED", "source_id": "d", "target_id": "ev", "evidence": "caused by Warfarin"}));
            r.push(json!({"type": "HAS_CHART", "source_id": "p", "target_id": "c", "evidence": "holds chart C-88"}));
        }
        if has("Mina Cho") {
            e.push(json!({"id": "p", "type": "Patient", "name": "Mina Cho", "properties": {"age": 300}, "evidence": "Mina Cho"}));
            e.push(json!({"id": "d", "type": "Drug", "name": "Metformin", "properties": {"dose_mg": 500}, "evidence": "Metformin 500 mg"}));
            e.push(json!({"id": "ev", "type": "Event", "name": "nausea", "properties": {"severity": "light"}, "evidence": "mild nausea"}));
            e.push(json!({"id": "c1", "type": "Chart", "name": "chart C-91", "properties": {"chart_no": "C-91"}, "evidence": "chart C-91"}));
            e.push(json!({"id": "c2", "type": "Chart", "name": "chart C-92", "properties": {"chart_no": "C-92"}, "evidence": "chart C-92"}));
            r.push(json!({"type": "PRESCRIBED", "source_id": "p", "target_id": "d", "evidence": "takes Metformin"}));
            r.push(json!({"type": "EXPERIENCED", "source_id": "p", "target_id": "ev", "evidence": "reported mild nausea"}));
            r.push(json!({"type": "HAS_CHART", "source_id": "p", "target_id": "c1", "evidence": "holds chart C-91"}));
            r.push(json!({"type": "HAS_CHART", "source_id": "p", "target_id": "c2", "evidence": "Mina Cho has two charts"}));
        }
        json!({"entities": e, "relations": r}).to_string()
    }

    type Calls = Arc<Mutex<Vec<(String, String)>>>;

    fn clinic_engine() -> (Arc<OntologyEngine>, Calls) {
        let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let mock = MockModelProvider::new("clinic").with_handler(move |req, _| {
            let model = req
                .model_override
                .clone()
                .unwrap_or_else(|| "<default>".into());
            let head = req
                .system_prompt
                .split(':')
                .next()
                .unwrap_or_default()
                .to_string();
            s.lock().unwrap().push((head.clone(), model));
            if head == "SCHEMA_INDUCTION" {
                return Ok(serde_json::to_string(&clinic_schema()).unwrap());
            }
            Ok(reply(&req.user_prompt))
        });
        engine.register_provider(Arc::new(mock), true);
        (engine, seen)
    }

    async fn run(
        engine: &Arc<OntologyEngine>,
        text: &str,
        name: &str,
        opts: ExtractionOptions,
    ) -> Value {
        engine
            .extract_sync(
                text.as_bytes(),
                name.into(),
                Some("text/plain".into()),
                opts,
            )
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn opts(mode: SchemaMode, schema: Option<OntologySchema>) -> ExtractionOptions {
        ExtractionOptions {
            schema_mode: mode,
            output_format: OutputFormat::PropertyGraph,
            ontology_schema: schema,
            ..Default::default()
        }
    }

    fn graph(doc: &Value) -> (Vec<Entity>, Vec<Relation>) {
        (
            serde_json::from_value(doc["entities"].clone()).unwrap(),
            serde_json::from_value(doc["relations"].clone()).unwrap(),
        )
    }

    fn named<'a>(doc: &'a Value, n: &str) -> Option<&'a Value> {
        doc["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["properties"]["name"] == n)
    }

    #[test]
    fn only_the_benchmark_schema_takes_the_tuned_regimes() {
        assert!(!is_tuned_profile(&clinic_schema()));
        assert!(is_tuned_profile(&open_schema()));
    }

    #[tokio::test]
    async fn every_mode_and_every_document_keeps_the_user_schema() {
        let (engine, _) = clinic_engine();
        let schema = clinic_schema();
        for mode in [SchemaMode::Strict, SchemaMode::Hybrid, SchemaMode::Auto] {
            for (name, text) in [("a.txt", DOC_A), ("b.txt", DOC_B)] {
                let doc = run(&engine, text, name, opts(mode, Some(schema.clone()))).await;
                assert_eq!(doc["meta"]["extraction_strategy"], "grounded_v17");
                let (ents, rels) = graph(&doc);
                let v = validate_graph(&schema, mode, &ents, &rels);
                assert!(v.is_empty(), "{mode:?} {name}: {v:#?}");
                // St. Olav is not in the text: held as ungrounded in every mode.
                assert!(
                    !ents.iter().any(|e| e.entity_type == "Hospital"),
                    "{mode:?} kept an ungrounded entity"
                );
                if text == DOC_A {
                    assert!(doc["held"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|h| h["reason"] == "evidence_not_found" && h["name"] == "St. Olav"));
                }
                if text == DOC_B {
                    // Age 300 breaks the range; `light` is no severity; two charts break 1:1.
                    let mina = named(&doc, "Mina Cho").unwrap();
                    assert!(mina["properties"].get("age").is_none(), "{mode:?}");
                    let nausea = named(&doc, "nausea").unwrap();
                    assert!(nausea["properties"].get("severity").is_none(), "{mode:?}");
                    let charts = rels
                        .iter()
                        .filter(|r| r.relation_type == "HAS_CHART")
                        .count();
                    assert_eq!(charts, 1, "{mode:?}: one_to_one keeps one chart");
                } else {
                    let jonas = named(&doc, "Jonas Berg").unwrap();
                    assert_eq!(jonas["properties"]["age"], json!(67));
                    assert_eq!(
                        named(&doc, "Warfarin").unwrap()["properties"]["dose_mg"],
                        json!(5.0)
                    );
                    let ev = named(&doc, "nosebleed").unwrap();
                    assert_eq!(ev["properties"]["severity"], "severe");
                    assert_eq!(ev["properties"]["date"], "2024-02-11");
                    let rx = rels
                        .iter()
                        .find(|r| r.relation_type == "PRESCRIBED")
                        .unwrap();
                    assert_eq!(rx.properties["daily"], json!(true));
                    assert_eq!(rels.len(), 4, "{mode:?}: {rels:?}");
                }
            }
        }
    }

    #[tokio::test]
    async fn auto_mode_without_a_schema_induces_one_and_follows_it() {
        let (engine, seen) = clinic_engine();
        let doc = run(&engine, DOC_A, "a.txt", opts(SchemaMode::Auto, None)).await;
        let heads: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|(h, _)| h.clone())
            .collect();
        assert_eq!(heads.first().map(String::as_str), Some("SCHEMA_INDUCTION"));
        let schema: OntologySchema = serde_json::from_value(doc["schema"].clone()).unwrap();
        assert!(schema.entity_types.iter().any(|t| t.name == "Drug"));
        let (ents, rels) = graph(&doc);
        assert!(validate_graph(&clinic_schema(), SchemaMode::Auto, &ents, &rels).is_empty());
        assert_eq!(
            named(&doc, "nosebleed").unwrap()["properties"]["severity"],
            "severe"
        );
    }

    #[tokio::test]
    async fn model_override_reaches_every_call_and_meta() {
        let (engine, seen) = clinic_engine();
        let mut o = opts(SchemaMode::Strict, Some(clinic_schema()));
        o.provider = Some(ProviderOptions {
            name: None,
            model: Some("acme/med-xl".into()),
        });
        let doc = run(&engine, DOC_A, "a.txt", o).await;
        assert_eq!(doc["meta"]["model_used"], "acme/med-xl");
        let seen = seen.lock().unwrap();
        assert!(!seen.is_empty());
        assert!(seen.iter().all(|(_, m)| m == "acme/med-xl"), "{seen:?}");
    }

    #[tokio::test]
    async fn every_grounded_strategy_version_routes_custom_schemas_the_same_way() {
        let (engine, _) = clinic_engine();
        for v in [
            "grounded_v14",
            "grounded_v15",
            "grounded_v16",
            "grounded_v17",
        ] {
            let mut o = opts(SchemaMode::Strict, Some(clinic_schema()));
            o.extraction_strategy = v.into();
            let doc = run(&engine, DOC_A, &format!("{v}.txt"), o).await;
            assert_eq!(doc["meta"]["extraction_strategy"], v);
            assert_eq!(
                named(&doc, "Warfarin").unwrap()["properties"]["dose_mg"],
                json!(5.0),
                "{v}"
            );
        }
    }
}
