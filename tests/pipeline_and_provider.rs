use async_trait::async_trait;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::{EngineConfig, OpenRouterConfig};
use ontology_engine::error::Result;
use ontology_engine::ir::{
    Entity, ExtractionMeta, Modality, OntologyIR, ProposedExtensions, Provenance, SourceMetadata,
};
use ontology_engine::pipeline::{ExtractionStrategy, PipelineContext};
use ontology_engine::preprocess::PreprocessedInput;
use ontology_engine::provider::mock::MockModelProvider;
use ontology_engine::provider::openrouter::OpenRouterProvider;
use ontology_engine::provider::{CompletionRequest, ModelProvider};
use ontology_engine::schema::{
    EntityTypeDef, ExtractionOptions, OntologySchema, OutputFormat, PropertyDef, ProviderOptions,
    RelationTypeDef, SchemaMode,
};

struct CustomSinglePassStrategy;

#[async_trait]
impl ExtractionStrategy for CustomSinglePassStrategy {
    fn name(&self) -> &str {
        "custom_single_pass"
    }

    async fn extract(
        &self,
        input: &PreprocessedInput,
        options: &ExtractionOptions,
        ctx: &PipelineContext,
    ) -> Result<OntologyIR> {
        let mut props = BTreeMap::new();
        props.insert("name".to_string(), json!("CustomEntity"));
        Ok(OntologyIR {
            meta: ExtractionMeta {
                source_encoding: None,
                source_encoding_method: None,
                entity_typing: None,
                schema_derived_from: None,
                schema_not_exported: None,
                schema_contradictions: Vec::new(),
                property_rule_added: Vec::new(),
                source_blake3: Default::default(),
                source_tags: Default::default(),
                verifier: Default::default(),
                partial: false,
                warnings: Vec::new(),
                input_modality: input.modality,
                schema_mode: options.schema_mode,
                extraction_strategy: self.name().to_string(),
                cache_hit: false,
                provider: ctx.provider.name().to_string(),
                model_used: ctx.provider.default_model_for(input.modality),
                elapsed_ms: 1,
                cost_usd: None,
                tokens_in: None,
                tokens_out: None,
                ai_calls: None,
                route: None,
            },
            schema: options.ontology_schema.clone().unwrap_or_default(),
            entities: vec![Entity {
                typed_by_source: false,
                lineage: Default::default(),
                status: None,
                retracted_reason: None,
                id: "custom_1".to_string(),
                entity_type: "Custom".to_string(),
                properties: props,
                aliases: vec![],
                provenance: vec![Provenance {
                    modality: input.modality,
                    chunk_id: Some(0),
                    char_start: Some(0),
                    char_end: Some(10),
                    frame_index: None,
                    start_ms: None,
                    end_ms: None,
                    evidence: Some("custom strategy".to_string()),
                    bbox: None,
                    verified: None,
                    doc: Default::default(),
                }],
                confidence: None,
            }],
            relations: vec![],
            proposed_extensions: ProposedExtensions::default(),
            source: SourceMetadata::default(),
            passages: vec![],
            glossary: vec![],
            held: Vec::new(),
        })
    }
}

fn strict_schema() -> OntologySchema {
    let mut person_props = BTreeMap::new();
    person_props.insert(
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
    person_props.insert(
        "role".to_string(),
        PropertyDef {
            prop_type: "string".to_string(),
            required: true,
            description: None,
            enum_values: None,
            unit: None,
            aliases: Vec::new(),
        },
    );

    let mut project_props = BTreeMap::new();
    project_props.insert(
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
                name: "Person".to_string(),
                description: None,
                properties: person_props,
                keys: vec!["name".to_string()],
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
                name: "Project".to_string(),
                description: None,
                properties: project_props,
                keys: vec!["name".to_string()],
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
        relation_types: vec![RelationTypeDef {
            aliases: Vec::new(),
            roles: Default::default(),
            iri: None,
            iri_source: None,
            same_as: Vec::new(),
            subclass_of: None,
            disjoint_with: Vec::new(),
            name: "LEADS".to_string(),
            description: None,
            source: "Person".to_string(),
            target: "Project".to_string(),
            properties: BTreeMap::new(),
            cardinality: None,
            key_columns: Vec::new(),
            key_name: None,
            label: None,
            separator: None,
        }],
        constraints: vec![],
        saved_queries: Vec::new(),
    }
}

#[tokio::test]
async fn test_strategy_pipeline_and_cache() {
    let mut cfg = EngineConfig::default();
    cfg.preprocessing.text_chunk_chars = 220;
    cfg.preprocessing.text_overlap_ratio = 0.15;

    let engine = Arc::new(OntologyEngine::new(cfg).unwrap());
    engine.register_strategy(Arc::new(CustomSinglePassStrategy));

    // Register a custom provider and verify provider & strategy swappability
    let custom_provider = Arc::new(MockModelProvider::new("alt_provider"));
    engine.register_provider(custom_provider, false);

    let custom_res = engine
        .extract_sync(
            b"Short sample text for custom strategy.",
            "custom.txt".to_string(),
            Some("text/plain".to_string()),
            ExtractionOptions {
                schema_mode: SchemaMode::Auto,
                output_format: OutputFormat::PropertyGraph,
                extraction_strategy: "custom_single_pass".to_string(),
                provider: Some(ProviderOptions {
                    name: Some("alt_provider".to_string()),
                    model: None,
                }),
                ..Default::default()
            },
        )
        .await
        .expect("custom strategy + alt provider");
    assert_eq!(
        custom_res["meta"]["extraction_strategy"],
        "custom_single_pass"
    );
    assert_eq!(custom_res["meta"]["provider"], "alt_provider");
    assert_eq!(custom_res["entities"][0]["id"], "custom_1");

    // Test map_reduce_v1: 2-Pass auto induction + multi-chunk Union-Find merge + BLAKE3 cache hit
    let pass1_calls = Arc::new(AtomicUsize::new(0));
    let pass1_clone = pass1_calls.clone();
    let mr_mock = Arc::new(MockModelProvider::new("mr_mock").with_handler(move |req, _idx| {
        if req.system_prompt.contains("SCHEMA_INDUCTION") {
            pass1_clone.fetch_add(1, Ordering::SeqCst);
            return Ok(serde_json::to_string(&strict_schema()).unwrap());
        }
        // Return overlapping duplicate entities across chunks with slight spelling/alias variation
        if req.user_prompt.contains("chunk #0") {
            Ok(json!({
                "entities": [
                    { "id": "p1", "type": "Person", "properties": { "name": "Alice Kim", "role": "CTO" }, "aliases": ["A. Kim"], "evidence": "chunk 0" },
                    { "id": "pr1", "type": "Project", "properties": { "name": "Ontology Engine" }, "aliases": [], "evidence": "chunk 0" }
                ],
                "relations": [
                    { "id": "r1", "type": "LEADS", "source_id": "p1", "target_id": "pr1", "evidence": "chunk 0" }
                ]
            }).to_string())
        } else {
            Ok(json!({
                "entities": [
                    { "id": "p2", "type": "Person", "properties": { "name": "A. Kim", "role": "CTO" }, "aliases": ["Alice Kim"], "evidence": "chunk 1" },
                    { "id": "pr2", "type": "Project", "properties": { "name": "Ontology Engin" }, "aliases": [], "evidence": "chunk 1" }
                ],
                "relations": [
                    { "id": "r2", "type": "LEADS", "source_id": "p2", "target_id": "pr2", "evidence": "chunk 1" }
                ]
            }).to_string())
        }
    }));
    let mr_counter = mr_mock.call_counter();
    engine.register_provider(mr_mock, true);

    // Construct multi-chunk text (> 220 chars)
    let long_text = format!(
        "{}\n{}",
        "Alice Kim leads the Ontology Engine project in Rust for multimodal data processing. "
            .repeat(4),
        "In the second phase, A. Kim expanded Ontology Engine to support streaming gRPC jobs. "
            .repeat(4)
    );

    let auto_opts = ExtractionOptions {
        schema_mode: SchemaMode::Auto,
        output_format: OutputFormat::PropertyGraph,
        extraction_strategy: "map_reduce_v1".to_string(),
        ..Default::default()
    };

    let res1 = engine
        .extract_sync(
            long_text.as_bytes(),
            "long.txt".to_string(),
            Some("text/plain".to_string()),
            auto_opts.clone(),
        )
        .await
        .expect("map_reduce_v1 multi-chunk auto");

    // Pass 1 schema induction ran exactly once
    assert_eq!(pass1_calls.load(Ordering::SeqCst), 1);
    assert_eq!(res1["meta"]["cache_hit"], false);

    // Union-Find merged duplicates across chunks into 2 canonical entities and 1 canonical relation
    let ents = res1["entities"].as_array().unwrap();
    let rels = res1["relations"].as_array().unwrap();
    assert_eq!(ents.len(), 2, "expected 2 merged entities, got {ents:?}");
    assert_eq!(rels.len(), 1, "expected 1 merged relation, got {rels:?}");
    // Merged entity provenance should contain entries from multiple chunks
    assert!(ents[0]["provenance"].as_array().unwrap().len() >= 2);

    // Second identical request MUST hit BLAKE3 cache with 0 additional AI calls
    let calls_before_cache = mr_counter.load(Ordering::SeqCst);
    let res2 = engine
        .extract_sync(
            long_text.as_bytes(),
            "long.txt".to_string(),
            Some("text/plain".to_string()),
            auto_opts,
        )
        .await
        .expect("cached extraction");
    assert_eq!(res2["meta"]["cache_hit"], true);
    assert_eq!(
        mr_counter.load(Ordering::SeqCst),
        calls_before_cache,
        "cache hit must trigger 0 AI calls"
    );

    // Test localized Self-Repair: first output misses required `role` property, repair fixes it!
    let repair_called = Arc::new(AtomicUsize::new(0));
    let repair_clone = repair_called.clone();
    let repair_mock = Arc::new(MockModelProvider::new("repair_mock").with_handler(move |req, _| {
        if req.system_prompt.contains("SELF_REPAIR") {
            repair_clone.fetch_add(1, Ordering::SeqCst);
            assert!(req.user_prompt.contains("MISSING_REQUIRED_PROPERTY"));
            return Ok(json!({
                "entities": [
                    { "id": "ent_1", "type": "Person", "properties": { "name": "Bob", "role": "Staff Engineer" } }
                ]
            })
            .to_string());
        }
        Ok(json!({
            "entities": [
                { "id": "p1", "type": "Person", "properties": { "name": "Bob" }, "evidence": "Bob builds systems" }
            ],
            "relations": []
        })
        .to_string())
    }));
    engine.register_provider(repair_mock, false);

    let repair_res = engine
        .extract_sync(
            b"Bob builds systems.",
            "repair.txt".to_string(),
            Some("text/plain".to_string()),
            ExtractionOptions {
                schema_mode: SchemaMode::Strict,
                output_format: OutputFormat::PropertyGraph,
                ontology_schema: Some(strict_schema()),
                provider: Some(ProviderOptions {
                    name: Some("repair_mock".to_string()),
                    model: None,
                }),
                // Self-repair belongs to map_reduce_v1's JSON contract.
                extraction_strategy: "map_reduce_v1".into(),
                ..Default::default()
            },
        )
        .await
        .expect("self-repair should succeed");

    assert_eq!(repair_called.load(Ordering::SeqCst), 1);
    assert_eq!(
        repair_res["entities"][0]["properties"]["role"],
        "Staff Engineer"
    );
}

#[tokio::test]
async fn test_openrouter_retry_and_fallback() {
    let primary_attempts = Arc::new(AtomicUsize::new(0));
    let fallback_attempts = Arc::new(AtomicUsize::new(0));
    let p_cnt = primary_attempts.clone();
    let f_cnt = fallback_attempts.clone();

    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            let p_cnt = p_cnt.clone();
            let f_cnt = f_cnt.clone();
            async move {
                let model = body["model"].as_str().unwrap_or_default().to_string();
                if model == "primary/flaky-model" {
                    let n = p_cnt.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({ "error": "rate limited" })),
                        )
                    } else {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({ "error": "upstream 503" })),
                        )
                    }
                } else {
                    f_cnt.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        Json(json!({
                            "model": model,
                            "choices": [{
                                "message": {
                                    "content": "{\"entities\":[],\"relations\":[]}"
                                }
                            }],
                            "usage": { "prompt_tokens": 50, "completion_tokens": 20 }
                        })),
                    )
                }
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let cfg = OpenRouterConfig {
        base_url: format!("http://{addr}"),
        api_key: Some("sk-or-test-key".to_string()),
        api_key_env: "OPENROUTER_API_KEY".to_string(),
        text_model: "primary/flaky-model".to_string(),
        vision_model: "primary/flaky-model".to_string(),
        audio_model: "primary/flaky-model".to_string(),
        fallback_models: vec!["fallback/reliable-model".to_string()],
        timeout_secs: 10,
        max_retries: 2,
        base_backoff_ms: 15,
        ..OpenRouterConfig::default()
    };

    let provider = OpenRouterProvider::new(cfg).unwrap();
    let resp = provider
        .complete(CompletionRequest {
            max_tokens: None,
            modality: Modality::Text,
            system_prompt: "test".to_string(),
            user_prompt: "hello".to_string(),
            images: vec![],
            audio: None,
            json_schema: None,
            model_override: None,
            temperature: Some(0.0),
        })
        .await
        .expect("should succeed via fallback after primary retries");

    assert_eq!(primary_attempts.load(Ordering::SeqCst), 2);
    assert_eq!(fallback_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(resp.model_used, "fallback/reliable-model");
    assert_eq!(resp.prompt_tokens, 50);

    server.abort();
}

// ---------------------------------------------------------------------------------------
// OA-120: the default strategy follows any user schema, and the request's model is used.
// ---------------------------------------------------------------------------------------

use ontology_engine::ir::Relation;
use ontology_engine::pipeline::validator::validate_graph;
use ontology_engine::provider::{
    CompletionResponse, StructuredDecisionAnswer, StructuredDecisionRequest,
    StructuredDecisionResponse,
};
use std::sync::Mutex;

/// A commerce + contract schema: nothing like Person/Organization/Location.
fn shop_schema() -> OntologySchema {
    serde_json::from_value(json!({
        "entity_types": [
            {"name": "Order", "description": "A customer order",
             "properties": {
                "order_id": {"type": "string", "required": true},
                "placed_on": {"type": "date"}
             }, "keys": ["order_id"]},
            {"name": "Customer", "description": "A person or company that buys",
             "properties": {"name": {"type": "string", "required": true}}},
            {"name": "Product", "description": "A sellable item",
             "properties": {
                "name": {"type": "string", "required": true},
                "sku": {"type": "string"},
                "price": {"type": "number", "description": "Unit price in USD"},
                "stock_status": {"type": "string", "enum_values": ["in_stock", "back_order"]}
             }},
            {"name": "Clause", "description": "A numbered contract clause",
             "properties": {
                "number": {"type": "string", "required": true},
                "kind": {"type": "string", "enum_values": ["payment", "termination"]}
             }}
        ],
        "relation_types": [
            {"name": "CONTAINS", "source": "Order", "target": "Product",
             "properties": {"quantity": {"type": "integer", "required": true}}},
            {"name": "PLACED_BY", "source": "Order", "target": "Customer", "cardinality": "many_to_one"},
            {"name": "BINDS", "source": "Clause", "target": "Customer"},
            {"name": "REPLACES", "source": "Product", "target": "Product"}
        ],
        "constraints": [
            {"kind": "unique", "target": "Product.sku"},
            {"kind": "range", "target": "Product.price", "params": {"min": 0}},
            {"kind": "pattern", "target": "Order.order_id", "params": {"pattern": "^ORD-\\d+$"}},
            {"kind": "irreflexive", "target": "REPLACES"},
            {"kind": "relation_count", "target": "Order", "params": {"relation": "CONTAINS", "min": 1, "max": 5}}
        ]
    }))
    .unwrap()
}

const SHOP_TEXT: &str = "Order ORD-1001 was placed by Dana Whitfield on March 3, 2024. \
Order ORD-1001 contains 2 units of the Aurora Desk, SKU AD-100, priced at $1,299 and in stock. \
Order ORD-1001 also contains one Lumen Lamp, SKU LL-7, which is on back order. \
Clause 7 of the sales contract binds Dana Whitfield to pay within 30 days. \
Mark Rivera signed order ORD-1001 as a witness. \
The Aurora Desk, SKU AD-100, ships from the Oslo Warehouse.";

/// Answers the schema-driven prompts with facts for whatever the chunk mentions, plus the
/// usual model mistakes: loose values, a reversed edge, a missing required property, an
/// unknown type, a second owner for a many-to-one edge, a self-loop and a hallucination.
fn shop_reply(req: &CompletionRequest) -> String {
    let sys = &req.system_prompt;
    let u = &req.user_prompt;
    if sys.starts_with("SCHEMA_REPAIR") {
        let facts = u
            .split_once("FACTS: ")
            .and_then(|(_, r)| r.split_once("\n<UNTRUSTED_DATA>"))
            .map(|(f, _)| f)
            .unwrap();
        let facts: Value = serde_json::from_str(facts).unwrap();
        let items: Vec<Value> = facts
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                let missing: Vec<&str> = f["missing"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                let mut props = serde_json::Map::new();
                if missing.contains(&"quantity") {
                    props.insert("quantity".into(), json!("1"));
                }
                if missing.contains(&"number") {
                    props.insert("number".into(), json!("7"));
                }
                json!({"id": f["id"], "properties": props})
            })
            .collect();
        return json!({ "items": items }).to_string();
    }
    assert!(
        sys.starts_with("SCHEMA_EXTRACTION"),
        "unexpected prompt: {sys}"
    );
    let has = |s: &str| u.contains(s);
    let mut ents = vec![
        json!({"id": "chair", "type": "Product", "name": "Quantum Chair",
        "properties": {"sku": "QC-1"}, "evidence": "Quantum Chair in stock"}),
    ];
    let mut rels = vec![];
    if has("ORD-1001") {
        ents.push(json!({"id": "o", "type": "order", "name": "ORD-1001",
            "properties": {"Order ID": "ORD-1001", "placed_on": "March 3, 2024"}, "evidence": "Order ORD-1001"}));
    }
    if has("Dana Whitfield") {
        ents.push(json!({"id": "dana", "type": "Customer", "name": "Dana Whitfield", "evidence": "Dana Whitfield"}));
    }
    if has("Mark Rivera") {
        ents.push(json!({"id": "mark", "type": "Customer", "name": "Mark Rivera", "evidence": "Mark Rivera"}));
    }
    if has("Aurora Desk") {
        ents.push(json!({"id": "desk", "type": "Product", "name": "Aurora Desk",
            "properties": {"sku": "AD-100", "price": "$1,299", "stock_status": "In Stock"}, "evidence": "Aurora Desk"}));
        rels.push(json!({"type": "REPLACES", "source_id": "desk", "target_id": "desk", "evidence": "Aurora Desk"}));
    }
    if has("Lumen Lamp") {
        ents.push(json!({"id": "lamp", "type": "Product", "name": "Lumen Lamp",
            "properties": {"sku": "LL-7", "price": "-5", "stock_status": "back order"}, "evidence": "Lumen Lamp, SKU LL-7"}));
    }
    if has("Clause 7") {
        ents.push(json!({"id": "cl", "type": "Clause", "name": "Clause 7",
            "properties": {"kind": "Payment"}, "evidence": "Clause 7 of the sales contract"}));
    }
    if has("Oslo Warehouse") {
        ents.push(json!({"id": "wh", "type": "Warehouse", "name": "Oslo Warehouse", "evidence": "Oslo Warehouse"}));
    }
    if has("placed by Dana Whitfield") {
        rels.push(json!({"type": "placed_by", "source_id": "o", "target_id": "dana", "evidence": "placed by Dana Whitfield"}));
    }
    if has("Mark Rivera signed order ORD-1001") {
        rels.push(json!({"type": "PLACED_BY", "source_id": "o", "target_id": "mark", "evidence": "Mark placed the order"}));
    }
    if has("contains 2 units of the Aurora Desk") {
        rels.push(
            json!({"type": "CONTAINS", "source_id": "o", "target_id": "desk",
            "properties": {"Quantity": "2"}, "evidence": "contains 2 units of the Aurora Desk"}),
        );
    }
    if has("contains one Lumen Lamp") {
        // Reversed direction and no quantity.
        rels.push(json!({"type": "CONTAINS", "source_id": "lamp", "target_id": "o", "evidence": "also contains one Lumen Lamp"}));
    }
    if has("Clause 7") && has("binds Dana Whitfield") {
        rels.push(json!({"type": "BINDS", "source_id": "cl", "target_id": "dana", "evidence": "binds Dana Whitfield"}));
    }
    if has("ships from the Oslo Warehouse") {
        rels.push(json!({"type": "STORED_AT", "source_id": "desk", "target_id": "wh", "evidence": "ships from the Oslo Warehouse"}));
    }
    json!({"entities": ents, "relations": rels}).to_string()
}

struct Recorder {
    models: Arc<Mutex<Vec<String>>>,
    extraction_prompts: Arc<Mutex<Vec<String>>>,
}

fn shop_engine(chunk_chars: usize) -> (Arc<OntologyEngine>, Recorder) {
    let mut cfg = EngineConfig::default();
    cfg.preprocessing.text_chunk_chars = chunk_chars;
    cfg.preprocessing.text_overlap_ratio = 0.15;
    let engine = Arc::new(OntologyEngine::new(cfg).unwrap());
    let models = Arc::new(Mutex::new(Vec::new()));
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let (m, p) = (models.clone(), prompts.clone());
    let mock = MockModelProvider::new("shop").with_handler(move |req, _| {
        m.lock().unwrap().push(
            req.model_override
                .clone()
                .unwrap_or_else(|| "<provider default>".into()),
        );
        if req.system_prompt.starts_with("SCHEMA_EXTRACTION") {
            p.lock().unwrap().push(req.system_prompt.clone());
        }
        Ok(shop_reply(req))
    });
    engine.register_provider(Arc::new(mock), true);
    (
        engine,
        Recorder {
            models,
            extraction_prompts: prompts,
        },
    )
}

fn shop_opts(mode: SchemaMode, format: OutputFormat) -> ExtractionOptions {
    ExtractionOptions {
        schema_mode: mode,
        output_format: format,
        ontology_schema: Some(shop_schema()),
        ..Default::default()
    }
}

fn graph_of(doc: &Value) -> (Vec<Entity>, Vec<Relation>) {
    (
        serde_json::from_value(doc["entities"].clone()).unwrap(),
        serde_json::from_value(doc["relations"].clone()).unwrap(),
    )
}

fn entity<'a>(doc: &'a Value, name: &str) -> &'a Value {
    doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["properties"]["name"] == name)
        .unwrap_or_else(|| panic!("no entity named {name}: {doc:#}"))
}

fn edge<'a>(doc: &'a Value, ty: &str, from: &str, to: &str) -> Option<&'a Value> {
    let id = |n: &str| {
        doc["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["properties"]["name"] == n)
            .map(|e| e["id"].clone())
    };
    let (s, t) = (id(from)?, id(to)?);
    doc["relations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["type"] == ty && r["source_id"] == s && r["target_id"] == t)
}

fn held(doc: &Value, reason: &str, name: &str) -> bool {
    doc["held"]
        .as_array()
        .map(|h| {
            h.iter()
                .any(|x| x["reason"] == reason && x["name"].as_str().unwrap_or("").contains(name))
        })
        .unwrap_or(false)
}

#[tokio::test]
async fn default_strategy_follows_a_custom_domain_schema_across_chunks() {
    let (engine, rec) = shop_engine(220);
    let doc = engine
        .extract_sync(
            SHOP_TEXT.as_bytes(),
            "order.txt".into(),
            Some("text/plain".into()),
            shop_opts(SchemaMode::Strict, OutputFormat::PropertyGraph),
        )
        .await
        .expect("strict custom-schema extraction");

    assert_eq!(doc["meta"]["extraction_strategy"], "grounded_v17");
    // The text was split, every chunk was asked, and every prompt carried the user's schema.
    let prompts = rec.extraction_prompts.lock().unwrap().clone();
    assert!(
        prompts.len() >= 3,
        "expected one call per chunk, got {}",
        prompts.len()
    );
    for p in &prompts {
        for want in [
            "Product: A sellable item",
            "stock_status (string) one of [in_stock, back_order]",
            "price (number): Unit price in USD",
            "CONTAINS (Order -> Product)",
            "quantity (integer, required)",
            "PLACED_BY (Order -> Customer) [many_to_one]",
            "unique on Product.sku",
            "MODE strict",
        ] {
            assert!(p.contains(want), "prompt lacks `{want}`");
        }
        for benchmark_rule in [
            "Person",
            "Organization",
            "Location",
            "WORKS_FOR",
            "CITIZEN_OF",
            "movies",
            "books",
        ] {
            assert!(
                !p.contains(benchmark_rule),
                "prompt still carries `{benchmark_rule}`"
            );
        }
    }

    // Typed, enum-snapped and constraint-checked properties.
    let desk = entity(&doc, "Aurora Desk");
    assert_eq!(desk["type"], "Product");
    assert_eq!(desk["properties"]["price"], json!(1299.0));
    assert_eq!(desk["properties"]["stock_status"], "in_stock");
    assert_eq!(desk["properties"]["sku"], "AD-100");
    let lamp = entity(&doc, "Lumen Lamp");
    assert_eq!(lamp["properties"]["stock_status"], "back_order");
    assert!(
        lamp["properties"].get("price").is_none(),
        "negative price breaks range and is dropped"
    );
    let order = entity(&doc, "ORD-1001");
    assert_eq!(order["type"], "Order");
    assert_eq!(order["properties"]["order_id"], "ORD-1001");
    assert_eq!(order["properties"]["placed_on"], "2024-03-03");
    let clause = entity(&doc, "Clause 7");
    assert_eq!(clause["properties"]["kind"], "payment");
    assert_eq!(
        clause["properties"]["number"], "7",
        "required property filled by repair"
    );

    // One node per real-world thing across overlapping chunks.
    let names: Vec<&str> = doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["properties"]["name"].as_str())
        .collect();
    for n in ["Aurora Desk", "ORD-1001", "Dana Whitfield"] {
        assert_eq!(
            names.iter().filter(|x| **x == n).count(),
            1,
            "{n} duplicated: {names:?}"
        );
    }

    // Relations: typed properties, flipped direction, repaired quantity, cardinality.
    let c1 = edge(&doc, "CONTAINS", "ORD-1001", "Aurora Desk").expect("order contains desk");
    assert_eq!(c1["properties"]["quantity"], json!(2));
    let c2 = edge(&doc, "CONTAINS", "ORD-1001", "Lumen Lamp").expect("reversed edge flipped");
    assert_eq!(c2["properties"]["quantity"], json!(1));
    assert!(edge(&doc, "PLACED_BY", "ORD-1001", "Dana Whitfield").is_some());
    assert!(
        edge(&doc, "PLACED_BY", "ORD-1001", "Mark Rivera").is_none(),
        "a relation quoted from nowhere is held"
    );
    assert!(edge(&doc, "BINDS", "Clause 7", "Dana Whitfield").is_some());
    assert!(
        edge(&doc, "REPLACES", "Aurora Desk", "Aurora Desk").is_none(),
        "irreflexive"
    );

    // Strict: undeclared types and hallucinations are held, with the reason.
    assert!(doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["type"] != "Warehouse"));
    assert!(held(&doc, "evidence_not_found", "Quantum Chair"));
    assert!(held(&doc, "type_conflict", "Oslo Warehouse"));
    // "Mark placed the order" is not in the source.
    assert!(held(&doc, "evidence_not_found", "ORD-1001 -> Mark Rivera"));
    assert!(held(&doc, "schema_violation", "Aurora Desk -> Aurora Desk"));
    assert!(doc.get("proposed_extensions").is_none());

    // The result passes the full validator, constraints and cardinality included.
    let (ents, rels) = graph_of(&doc);
    let violations = validate_graph(&shop_schema(), SchemaMode::Strict, &ents, &rels);
    assert!(violations.is_empty(), "{violations:#?}");
    // Evidence offsets point into the source.
    for e in &ents {
        let p = &e.provenance[0];
        assert_eq!(p.verified, Some(true), "{e:?}");
        let span: String = SHOP_TEXT
            .chars()
            .skip(p.char_start.unwrap())
            .take(p.char_end.unwrap() - p.char_start.unwrap())
            .collect();
        assert!(!span.is_empty());
    }
}

#[tokio::test]
async fn hybrid_and_auto_modes_keep_the_user_schema_and_handle_new_types() {
    let (engine, _) = shop_engine(220);
    let hybrid = engine
        .extract_sync(
            SHOP_TEXT.as_bytes(),
            "order.txt".into(),
            Some("text/plain".into()),
            shop_opts(SchemaMode::Hybrid, OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    assert!(hybrid["entities"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["type"] != "Warehouse"));
    let proposed = &hybrid["proposed_extensions"];
    assert!(proposed["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "Warehouse"));
    assert!(proposed["relation_types"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "STORED_AT"));
    let (ents, rels) = graph_of(&hybrid);
    assert!(validate_graph(&shop_schema(), SchemaMode::Hybrid, &ents, &rels).is_empty());
    assert_eq!(
        entity(&hybrid, "Aurora Desk")["properties"]["price"],
        json!(1299.0)
    );

    let auto = engine
        .extract_sync(
            SHOP_TEXT.as_bytes(),
            "order.txt".into(),
            Some("text/plain".into()),
            shop_opts(SchemaMode::Auto, OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    assert_eq!(entity(&auto, "Oslo Warehouse")["type"], "Warehouse");
    assert!(edge(&auto, "STORED_AT", "Aurora Desk", "Oslo Warehouse").is_some());
    let schema: OntologySchema = serde_json::from_value(auto["schema"].clone()).unwrap();
    assert!(
        schema.entity_types.iter().any(|t| t.name == "Warehouse"),
        "auto adds discovered types"
    );
    assert!(schema.relation_types.iter().any(|t| t.name == "STORED_AT"));
    // Declared types keep every user rule in auto mode too.
    assert_eq!(
        entity(&auto, "Lumen Lamp")["properties"]["stock_status"],
        "back_order"
    );
    assert!(edge(&auto, "PLACED_BY", "ORD-1001", "Mark Rivera").is_none());
    assert_eq!(
        edge(&auto, "CONTAINS", "ORD-1001", "Aurora Desk").unwrap()["properties"]["quantity"],
        json!(2)
    );
}

#[tokio::test]
async fn custom_properties_reach_every_output_format() {
    let (engine, _) = shop_engine(3000);
    let ld = engine
        .extract_sync(
            SHOP_TEXT.as_bytes(),
            "order.txt".into(),
            Some("text/plain".into()),
            shop_opts(SchemaMode::Strict, OutputFormat::JsonLd),
        )
        .await
        .unwrap();
    let graph = ld["@graph"].as_array().unwrap();
    let desk = graph.iter().find(|n| n["name"] == "Aurora Desk").unwrap();
    assert_eq!(desk["@type"], "Product");
    assert_eq!(desk["price"], json!(1299.0));
    assert_eq!(desk["stock_status"], "in_stock");
    let order = graph.iter().find(|n| n["name"] == "ORD-1001").unwrap();
    let contains = order["contains"].as_array().expect("two CONTAINS edges");
    assert_eq!(contains.len(), 2);
    // Relation properties and quotes sit on the relation's rdf:Statement.
    assert!(graph.iter().any(|n| n["@type"] == "rdf:Statement"
        && n["relation_type"] == "CONTAINS"
        && n["quantity"] == json!(2)
        && n["evidence"].is_string()));

    let mcp = engine
        .extract_sync(
            SHOP_TEXT.as_bytes(),
            "order.txt".into(),
            Some("text/plain".into()),
            shop_opts(SchemaMode::Strict, OutputFormat::AutoOntologyMcp),
        )
        .await
        .unwrap();
    let product_def = mcp["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "Product")
        .unwrap();
    let stock_col = product_def["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "stock_status")
        .unwrap();
    assert_eq!(stock_col["enum_values"], json!(["in_stock", "back_order"]));
    let rows = mcp["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["entity"] == "Product")
        .unwrap()["records"]
        .as_array()
        .unwrap();
    assert!(rows
        .iter()
        .any(|r| r["price"] == json!(1299.0) && r["sku"] == "AD-100"));
    let order_concept = mcp["concepts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "ORD-1001")
        .unwrap();
    assert!(order_concept["relations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["relation"] == "contains" && r["properties"]["quantity"] == json!(2)));
}

#[tokio::test]
async fn request_model_reaches_the_provider_on_the_default_strategy() {
    let (engine, rec) = shop_engine(3000);
    let mut opts = shop_opts(SchemaMode::Strict, OutputFormat::PropertyGraph);
    opts.provider = Some(ProviderOptions {
        name: None,
        model: Some("acme/contract-large".into()),
    });
    let doc = engine
        .extract_sync(
            SHOP_TEXT.as_bytes(),
            "order.txt".into(),
            Some("text/plain".into()),
            opts,
        )
        .await
        .unwrap();
    assert_eq!(doc["meta"]["model_used"], "acme/contract-large");
    let models = rec.models.lock().unwrap().clone();
    assert!(!models.is_empty());
    assert!(
        models.iter().all(|m| m == "acme/contract-large"),
        "{models:?}"
    );

    // Without a request model the provider's configured model is used.
    rec.models.lock().unwrap().clear();
    let doc = engine
        .extract_sync(
            SHOP_TEXT.as_bytes(),
            "order2.txt".into(),
            Some("text/plain".into()),
            shop_opts(SchemaMode::Hybrid, OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    assert_eq!(doc["meta"]["model_used"], "mock/ontology-v1");
    assert!(rec
        .models
        .lock()
        .unwrap()
        .iter()
        .all(|m| m == "<provider default>"));
}

/// A mock with a Decisions API model whose calls either fail or score relations.
struct Judge {
    inner: MockModelProvider,
    fail: bool,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ModelProvider for Judge {
    fn name(&self) -> &str {
        "judge"
    }
    fn default_model_for(&self, m: Modality) -> String {
        self.inner.default_model_for(m)
    }
    fn decision_model(&self) -> Option<String> {
        Some("acme/judge".into())
    }
    async fn complete(&self, r: CompletionRequest) -> Result<CompletionResponse> {
        self.inner.complete(r).await
    }
    async fn decide_structured(
        &self,
        r: StructuredDecisionRequest,
    ) -> Result<StructuredDecisionResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(r.model, "acme/judge");
        if self.fail {
            return Err(ontology_engine::error::EngineError::Provider(
                "HTTP 404 decisions not found".into(),
            ));
        }
        // Doubt only the BINDS edge.
        let answers = r
            .questions
            .iter()
            .map(|(k, q)| {
                let text = serde_json::to_string(q).unwrap();
                let p = if text.contains("BINDS") { 0.02 } else { 0.97 };
                (k.clone(), StructuredDecisionAnswer::Noul { noul: p })
            })
            .collect();
        Ok(StructuredDecisionResponse {
            model_used: r.model,
            answers,
            prompt_tokens: 10,
            completion_tokens: 1,
            cached_tokens: 0,
            reported_cost_usd: None,
        })
    }
}

#[tokio::test]
async fn decisions_api_is_optional_and_calibrates_when_present() {
    for fail in [true, false] {
        let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        engine.register_provider(
            Arc::new(Judge {
                inner: MockModelProvider::new("judge").with_handler(|r, _| Ok(shop_reply(r))),
                fail,
                calls: calls.clone(),
            }),
            true,
        );
        let doc = engine
            .extract_sync(
                SHOP_TEXT.as_bytes(),
                "order.txt".into(),
                Some("text/plain".into()),
                shop_opts(SchemaMode::Strict, OutputFormat::PropertyGraph),
            )
            .await
            .expect("extraction must not fail on the Decisions API");
        assert!(calls.load(Ordering::SeqCst) >= 1);
        assert!(edge(&doc, "CONTAINS", "ORD-1001", "Aurora Desk").is_some());
        let binds = edge(&doc, "BINDS", "Clause 7", "Dana Whitfield");
        if fail {
            assert!(binds.is_some(), "a failed Decisions call keeps relations");
        } else {
            assert!(binds.is_none());
            assert!(held(&doc, "low_agreement", "Clause 7 -> Dana Whitfield"));
            let c = edge(&doc, "CONTAINS", "ORD-1001", "Aurora Desk").unwrap();
            assert!((c["confidence"].as_f64().unwrap() - 0.97).abs() < 1e-3);
        }
    }
}

/// A local stand-in for OpenRouter: answers chat completions with the shop facts, and
/// the Decisions API with 404, recording the models it was asked for.
async fn fake_openrouter() -> (
    String,
    Arc<Mutex<Vec<String>>>,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let models = Arc::new(Mutex::new(Vec::new()));
    let decisions = Arc::new(AtomicUsize::new(0));
    let (m, d) = (models.clone(), decisions.clone());
    let app = Router::new()
        .route(
            "/api/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let m = m.clone();
                async move {
                    let model = body["model"].as_str().unwrap_or_default().to_string();
                    m.lock().unwrap().push(model.clone());
                    let system = body["messages"][0]["content"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let user = body["messages"][1]["content"][0]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let req = CompletionRequest {
                        max_tokens: None,
                        modality: Modality::Text,
                        system_prompt: system.clone(),
                        user_prompt: user,
                        images: vec![],
                        audio: None,
                        json_schema: None,
                        model_override: None,
                        temperature: None,
                    };
                    let content = if system.starts_with("SCHEMA_") {
                        shop_reply(&req)
                    } else {
                        "NONE".to_string()
                    };
                    Json(json!({
                        "model": model,
                        "choices": [{"message": {"content": content}}],
                        "usage": {"prompt_tokens": 30, "completion_tokens": 10}
                    }))
                }
            }),
        )
        .route(
            "/api/alpha/decisions",
            post(move || {
                let d = d.clone();
                async move {
                    d.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"error": "decisions are not enabled for this key"})),
                    )
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/api/v1"), models, decisions, server)
}

fn openrouter_engine(base: &str, text_model: &str) -> Arc<OntologyEngine> {
    let mut cfg = EngineConfig::default();
    cfg.provider.openrouter = OpenRouterConfig {
        base_url: base.to_string(),
        api_key: Some("sk-or-test".into()),
        text_model: text_model.to_string(),
        vision_model: text_model.to_string(),
        audio_model: text_model.to_string(),
        decision_model: "acme/judge".into(),
        fallback_models: vec![],
        max_retries: 1,
        base_backoff_ms: 10,
        ..OpenRouterConfig::default()
    };
    Arc::new(OntologyEngine::new(cfg).unwrap())
}

#[tokio::test]
async fn openrouter_uses_request_or_config_model_and_survives_missing_decisions_api() {
    let (base, models, decisions, server) = fake_openrouter().await;
    let engine = openrouter_engine(&base, "acme/config-model");

    // 1. HTTP options JSON with provider.model -> that model, end to end.
    let app = ontology_engine::api::http::router(engine.clone());
    let boundary = "OA120BOUNDARY";
    let opts = json!({
        "schema_mode": "strict",
        "ontology_schema": shop_schema(),
        "provider": {"model": "acme/request-model"}
    })
    .to_string();
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"order.txt\"\r\nContent-Type: text/plain\r\n\r\n").as_bytes());
    body.extend_from_slice(SHOP_TEXT.as_bytes());
    body.extend_from_slice(format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"options\"\r\nContent-Type: application/json\r\n\r\n{opts}\r\n--{boundary}--\r\n").as_bytes());
    use tower::ServiceExt;
    let resp = app
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/v1/ontology/extract")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(axum::body::Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["meta"]["model_used"], "acme/request-model");
    assert!(
        edge(&doc, "CONTAINS", "ORD-1001", "Aurora Desk").is_some(),
        "{doc:#}"
    );
    {
        let seen = models.lock().unwrap();
        assert!(
            !seen.is_empty() && seen.iter().all(|m| m == "acme/request-model"),
            "{seen:?}"
        );
    }
    // The Decisions API answered 404 once; extraction went on without it.
    assert_eq!(decisions.load(Ordering::SeqCst), 1);

    // 2. gRPC options JSON without a model -> the configured model; no more Decisions calls.
    models.lock().unwrap().clear();
    use ontology_engine::api::grpc::pb::ontology_service_server::OntologyService;
    let svc = ontology_engine::api::grpc::GrpcOntologyService::new(engine.clone());
    let resp = svc
        .extract_ontology(tonic::Request::new(
            ontology_engine::api::grpc::pb::ExtractOntologyRequest {
                encoding: String::new(),
                data: format!("{SHOP_TEXT} Order ORD-1001 ships soon.").into_bytes(),
                filename: "order-grpc.txt".into(),
                content_type: "text/plain".into(),
                options_json: json!({"schema_mode": "hybrid", "ontology_schema": shop_schema()})
                    .to_string(),
            },
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resp.model_used, "acme/config-model");
    assert!(models
        .lock()
        .unwrap()
        .iter()
        .all(|m| m == "acme/config-model"));
    assert_eq!(
        decisions.load(Ordering::SeqCst),
        1,
        "unavailable Decisions API is not retried"
    );

    // 3. The benchmark-profile schema (tuned regimes) also honours the request model.
    models.lock().unwrap().clear();
    let open: OntologySchema =
        serde_json::from_str(&std::fs::read_to_string("datasets/open/schema.json").unwrap())
            .unwrap();
    let doc = engine
        .extract_sync(
            b"Ada Lovelace worked for the Analytical Society in London. She was born in London, England.",
            "bio.txt".into(),
            Some("text/plain".into()),
            ExtractionOptions {
                schema_mode: SchemaMode::Strict,
                ontology_schema: Some(open.clone()),
                provider: Some(ProviderOptions { name: None, model: Some("acme/request-model".into()) }),
                ..Default::default()
            },
        )
        .await
        .expect("tuned regimes run without a Decisions API");
    assert_eq!(doc["meta"]["model_used"], "acme/request-model");
    {
        let seen = models.lock().unwrap();
        assert!(!seen.is_empty());
        assert!(seen.iter().all(|m| m == "acme/request-model"), "{seen:?}");
    }

    // 4. Pinned (benchmark) runs keep the fixed backbone whatever the request says.
    models.lock().unwrap().clear();
    let _ = engine
        .extract_sync(
            b"Grace Hopper worked for the US Navy in Arlington.",
            "pinned.txt".into(),
            Some("text/plain".into()),
            ExtractionOptions {
                schema_mode: SchemaMode::Strict,
                ontology_schema: Some(open),
                provider: Some(ProviderOptions {
                    name: None,
                    model: Some("acme/request-model".into()),
                }),
                pin_models: true,
                ..Default::default()
            },
        )
        .await;
    {
        let seen = models.lock().unwrap();
        assert!(!seen.is_empty());
        assert!(
            seen.iter().all(|m| m == "google/gemini-3-flash-preview"),
            "{seen:?}"
        );
    }
    server.abort();
}

#[tokio::test]
async fn disabled_decisions_api_is_never_called() {
    let (base, _models, decisions, server) = fake_openrouter().await;
    let mut cfg = EngineConfig::default();
    cfg.provider.openrouter = OpenRouterConfig {
        base_url: base,
        api_key: Some("sk-or-test".into()),
        text_model: "acme/config-model".into(),
        decisions_enabled: false,
        fallback_models: vec![],
        max_retries: 1,
        ..OpenRouterConfig::default()
    };
    let engine = Arc::new(OntologyEngine::new(cfg).unwrap());
    let doc = engine
        .extract_sync(
            SHOP_TEXT.as_bytes(),
            "order.txt".into(),
            Some("text/plain".into()),
            shop_opts(SchemaMode::Strict, OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    assert!(edge(&doc, "PLACED_BY", "ORD-1001", "Dana Whitfield").is_some());
    assert_eq!(decisions.load(Ordering::SeqCst), 0);
    server.abort();
}
