//! Log hygiene for grounded_v2, in its own test binary so the scoped tracing
//! subscriber sees every event.
#![allow(dead_code, unused_imports)]

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::ir::Modality;
use ontology_engine::pipeline::grounded_v2::{GroundedV2Config, GroundedV2Strategy};
use ontology_engine::provider::cassette::{CassetteMode, CassetteProvider};
use ontology_engine::provider::mock::MockModelProvider;
use ontology_engine::provider::{CompletionRequest, ModelProvider};
use ontology_engine::schema::{
    EntityTypeDef, ExtractionOptions, OntologySchema, OutputFormat, PropertyDef, RelationTypeDef,
    SchemaMode,
};

fn prop(t: &str) -> PropertyDef {
    PropertyDef {
        prop_type: t.into(),
        required: false,
        description: None,
        enum_values: None,
        unit: None,
        aliases: Vec::new(),
    }
}

fn schema() -> OntologySchema {
    let ent = |name: &str, props: &[&str], syn: &[&str]| EntityTypeDef {
        iri: None,
        iri_source: None,
        same_as: Vec::new(),
        subclass_of: None,
        name: name.into(),
        description: None,
        properties: props
            .iter()
            .map(|p| (p.to_string(), prop("string")))
            .collect::<BTreeMap<_, _>>(),
        keys: vec!["name".into()],
        synonyms: syn.iter().map(|s| s.to_string()).collect(),
        disjoint_with: Vec::new(),
        partition_key: Vec::new(),
        implied_name: false,
        related_synonyms: Vec::new(),
        broad_synonyms: Vec::new(),
        narrow_synonyms: Vec::new(),
        label: None,
    };
    let rel = |name: &str, s: &str, t: &str| RelationTypeDef {
        aliases: Vec::new(),
        roles: Default::default(),
        iri: None,
        iri_source: None,
        same_as: Vec::new(),
        subclass_of: None,
        disjoint_with: Vec::new(),
        name: name.into(),
        description: None,
        source: s.into(),
        target: t.into(),
        properties: BTreeMap::new(),
        cardinality: None,
        key_columns: Vec::new(),
        key_name: None,
        label: None,
        separator: None,
    };
    OntologySchema {
        entity_types: vec![
            ent("Person", &["name", "role"], &["employee"]),
            ent("Organization", &["name"], &["company"]),
            ent("Location", &["name"], &["city"]),
            ent("Project", &["name"], &["project"]),
        ],
        relation_types: vec![
            rel("WORKS_FOR", "Person", "Organization"),
            rel("LOCATED_IN", "Organization", "Location"),
            rel("LEADS", "Person", "Project"),
        ],
        constraints: vec![],
        saved_queries: Vec::new(),
    }
}

fn opts(format: OutputFormat) -> ExtractionOptions {
    ExtractionOptions {
        source_tags: Default::default(),
        verifier: Default::default(),
        base_iri: None,
        schema_mode: SchemaMode::Strict,
        output_format: format,
        extraction_strategy: "grounded_v2".into(),
        provider: None,
        ontology_schema: Some(schema()),
        source_title: None,
        source_author: None,
        pin_models: false,
        known_entities: Vec::new(),
        schema_warnings: Vec::new(),
        check_direction: false,
        ..Default::default()
    }
}

/// Finds the `[sN]` id of the unit containing `needle` in a text prompt.
fn sid(prompt: &str, needle: &str) -> String {
    prompt
        .lines()
        .find(|l| l.starts_with("[s") && l.contains(needle))
        .and_then(|l| l[1..].split(']').next())
        .map(str::to_string)
        .unwrap_or_else(|| "s999".into())
}

fn engine_with(provider: MockModelProvider) -> (Arc<OntologyEngine>, Arc<AtomicUsize>) {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    let counter = provider.call_counter();
    engine.register_provider(Arc::new(provider), true);
    engine.register_strategy(Arc::new(GroundedV2Strategy::new(
        GroundedV2Config::default(),
    )));
    (engine, counter)
}

const TEXT: &str = "Mina Park joined Lumen Labs as CTO in 2021. Lumen Labs is based in Busan.\n\nShe leads Project Aurora.";

fn text_handler(req: &CompletionRequest, _: usize) -> ontology_engine::error::Result<String> {
    let p = &req.user_prompt;
    let s1 = sid(p, "Mina Park joined");
    let s2 = sid(p, "based in Busan");
    let s3 = sid(p, "She leads");
    Ok(format!(
        "E|e1|Person|Mina Park|{s1}|role=CTO\n\
         E|e2|Organization|Lumen Labs|{s1}\n\
         E|e3|Location|Busan|{s2}\n\
         E|e4|Organization|Ghost Corp|{s1}\n\
         E|e5|Project|Project Aurora|{s3}\n\
         R|WORKS_FOR|e1|e2|{s1}\n\
         R|LOCATED_IN|e2|e3|{s2}\n\
         R|WORKS_FOR|e1|e4|{s1}\n\
         R?|LEADS|e1|e5|{s3}\n"
    ))
}

#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn logs_never_contain_source_text() {
    let buf = Buf::default();
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let (engine, _) = engine_with(MockModelProvider::new("mock").with_handler(text_handler));
    engine
        .extract_sync(
            TEXT.as_bytes(),
            "doc.txt".into(),
            Some("text/plain".into()),
            opts(OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    let logs = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("grounded_v2 extraction finished"),
        "logs captured"
    );
    assert!(logs.contains("fact held"));
    for secret in [
        "Mina Park",
        "Lumen Labs",
        "Ghost Corp",
        "Busan",
        "Project Aurora",
    ] {
        assert!(!logs.contains(secret), "log leaked source text '{secret}'");
    }
}
