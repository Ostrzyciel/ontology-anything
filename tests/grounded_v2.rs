//! grounded_v2: verification, held facts, deterministic tables, chunk cache,
//! escalation cap, cassettes, metrics and log hygiene. All offline (mock provider).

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

#[tokio::test]
async fn fabricated_quote_is_held_not_emitted() {
    let (engine, _) = engine_with(MockModelProvider::new("mock").with_handler(text_handler));
    let out = engine
        .extract_sync(
            TEXT.as_bytes(),
            "doc.txt".into(),
            Some("text/plain".into()),
            opts(OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    let names: Vec<&str> = out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["properties"]["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"Mina Park") && names.contains(&"Lumen Labs") && names.contains(&"Busan")
    );
    assert!(
        !names.contains(&"Ghost Corp"),
        "fabricated entity must not be emitted: {names:?}"
    );

    let held = out["held"].as_array().expect("held array present");
    let ghost = held
        .iter()
        .find(|h| h["name"] == "Ghost Corp")
        .expect("ghost entity held");
    assert_eq!(ghost["reason"], "evidence_not_found");
    assert!(held
        .iter()
        .any(|h| h["kind"] == "relation" && h["reason"] == "evidence_not_found"));
    assert!(
        held.iter()
            .any(|h| h["kind"] == "relation" && h["reason"] == "inferred_only"),
        "implied relation held: {held:?}"
    );

    // Every emitted fact has verified evidence and a confidence.
    for e in out["entities"].as_array().unwrap() {
        assert!(e["confidence"].as_f64().unwrap() > 0.0);
        let p = &e["provenance"][0];
        assert_eq!(p["verified"], json!(true));
        let ev = p["evidence"].as_str().unwrap();
        assert!(TEXT.contains(ev), "evidence must be verbatim source text");
        let (a, b) = (
            p["char_start"].as_u64().unwrap() as usize,
            p["char_end"].as_u64().unwrap() as usize,
        );
        let span: String = TEXT.chars().skip(a).take(b - a).collect();
        assert_eq!(span, e["properties"]["name"].as_str().unwrap());
    }
    let rels = out["relations"].as_array().unwrap();
    assert_eq!(
        rels.len(),
        2,
        "WORKS_FOR(Mina, Lumen) and LOCATED_IN(Lumen, Busan): {rels:?}"
    );
    assert!(rels.iter().all(|r| r["confidence"].as_f64().unwrap() > 0.0));
    let meta = &out["meta"];
    assert_eq!(meta["extraction_strategy"], "grounded_v2");
    assert_eq!(meta["route"], "small");
    assert_eq!(meta["ai_calls"], 1);
    assert!(meta["tokens_in"].as_u64().unwrap() > 0);
    assert!(meta["cost_usd"].is_number());
}

#[tokio::test]
async fn ungrounded_property_values_are_dropped() {
    let (engine, _) = engine_with(MockModelProvider::new("mock").with_handler(|req, _| {
        let s1 = sid(&req.user_prompt, "Mina Park joined");
        Ok(format!("E|e1|Person|Mina Park|{s1}|role=CEO\n"))
    }));
    let out = engine
        .extract_sync(
            TEXT.as_bytes(),
            "doc.txt".into(),
            Some("text/plain".into()),
            opts(OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    let e = &out["entities"][0];
    assert_eq!(e["properties"]["name"], "Mina Park");
    assert!(
        e["properties"].get("role").is_none(),
        "CEO is not in the source"
    );
}

#[tokio::test]
async fn auto_ontology_mcp_carries_only_verified_evidence() {
    let (engine, _) = engine_with(MockModelProvider::new("mock").with_handler(text_handler));
    let out = engine
        .extract_sync(
            TEXT.as_bytes(),
            "doc.txt".into(),
            Some("text/plain".into()),
            opts(OutputFormat::AutoOntologyMcp),
        )
        .await
        .unwrap();
    for rec in out["records"].as_array().unwrap() {
        for row in rec["records"].as_array().unwrap() {
            let ev = row["_evidence"].as_str().unwrap();
            assert!(TEXT.contains(ev));
        }
    }
    let concepts = serde_json::to_string(&out["concepts"]).unwrap();
    assert!(!concepts.contains("Ghost Corp"));
}

#[tokio::test]
async fn csv_rows_are_extracted_without_model_calls() {
    let csv = "employee,company,city\nMina Park,Lumen Labs,Busan\nJo Kim,Acme Robotics,Seoul\n\"Lee, Dana\",Lumen Labs,Busan\n";
    let (engine, counter) =
        engine_with(MockModelProvider::new("mock").with_handler(|_, _| Ok(String::new())));
    let out = engine
        .extract_sync(
            csv.as_bytes(),
            "team.csv".into(),
            Some("text/csv".into()),
            opts(OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "headers map through schema synonyms"
    );
    assert_eq!(out["meta"]["route"], "deterministic");
    let ents = out["entities"].as_array().unwrap();
    let mut names: Vec<(String, String)> = ents
        .iter()
        .map(|e| {
            (
                e["type"].as_str().unwrap().to_string(),
                e["properties"]["name"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            ("Location".into(), "Busan".into()),
            ("Location".into(), "Seoul".into()),
            ("Organization".into(), "Acme Robotics".into()),
            ("Organization".into(), "Lumen Labs".into()),
            ("Person".into(), "Jo Kim".into()),
            ("Person".into(), "Lee, Dana".into()),
            ("Person".into(), "Mina Park".into()),
        ]
    );
    let rels = out["relations"].as_array().unwrap();
    assert_eq!(rels.iter().filter(|r| r["type"] == "WORKS_FOR").count(), 3);
    assert_eq!(rels.iter().filter(|r| r["type"] == "LOCATED_IN").count(), 2);
    for e in ents {
        let p = &e["provenance"][0];
        let (a, b) = (
            p["char_start"].as_u64().unwrap() as usize,
            p["char_end"].as_u64().unwrap() as usize,
        );
        let cell: String = csv.chars().skip(a).take(b - a).collect();
        assert_eq!(
            cell,
            e["properties"]["name"].as_str().unwrap(),
            "cell offsets point at the value"
        );
    }
}

#[tokio::test]
async fn unresolved_headers_cost_one_mapping_call() {
    let csv =
        "Full Name,Employer,Notes\nMina Park,Lumen Labs,joined 2021\nJo Kim,Acme Robotics,remote\n";
    let (engine, counter) = engine_with(MockModelProvider::new("mock").with_handler(|req, _| {
        assert!(req.system_prompt.starts_with("GROUNDED_MAP_HEADERS"));
        Ok("M|0|Person\nM|1|Organization\nM|2|-\n".into())
    }));
    let out = engine
        .extract_sync(
            csv.as_bytes(),
            "team.csv".into(),
            Some("text/csv".into()),
            opts(OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    assert_eq!(out["entities"].as_array().unwrap().len(), 4);
    assert_eq!(out["relations"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn editing_one_chunk_recalls_only_that_chunk() {
    let paras = [
        "Mina Park joined Lumen Labs as CTO in 2021.",
        "Jo Kim works for Acme Robotics in Seoul.",
        "Dana Lee leads Project Aurora at Lumen Labs.",
    ];
    let prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = prompts.clone();
    let provider = MockModelProvider::new("mock").with_handler(move |req, _| {
        seen.lock().unwrap().push(req.user_prompt.clone());
        let p = &req.user_prompt;
        let mut out = String::new();
        for (needle, ty, name) in [
            ("Mina Park", "Person", "Mina Park"),
            ("Jo Kim", "Person", "Jo Kim"),
            ("Dana Lee", "Person", "Dana Lee"),
            ("Ji Choi", "Person", "Ji Choi"),
        ] {
            let s = sid(p, needle);
            if s != "s999" {
                out.push_str(&format!("E|e{}|{ty}|{name}|{s}\n", out.lines().count() + 1));
            }
        }
        Ok(out)
    });
    let (engine, counter) = engine_with(provider);
    let doc1 = paras.join("\n\n");
    let out1 = engine
        .extract_sync(
            doc1.as_bytes(),
            "d.txt".into(),
            Some("text/plain".into()),
            opts(OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    assert_eq!(out1["entities"].as_array().unwrap().len(), 3);
    let calls_cold = counter.load(Ordering::SeqCst);
    assert_eq!(
        calls_cold, 1,
        "three small chunks are batched into one call"
    );

    let doc2 = [
        paras[0],
        "Ji Choi works for Acme Robotics in Seoul.",
        paras[2],
    ]
    .join("\n\n");
    let out2 = engine
        .extract_sync(
            doc2.as_bytes(),
            "d.txt".into(),
            Some("text/plain".into()),
            opts(OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    assert_eq!(
        counter.load(Ordering::SeqCst) - calls_cold,
        1,
        "only the edited chunk calls the model"
    );
    let last = prompts.lock().unwrap().last().unwrap().clone();
    assert!(last.contains("Ji Choi") && !last.contains("Mina Park") && !last.contains("Dana Lee"));
    let names: Vec<&str> = out2["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["properties"]["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"Ji Choi") && names.contains(&"Mina Park") && names.contains(&"Dana Lee")
    );
    assert!(!names.contains(&"Jo Kim"));
}

#[tokio::test]
async fn escalation_is_capped_at_ten_percent() {
    // 20 candidates with an off-schema type: at most 2 may be escalated.
    let names: Vec<String> = (0..20).map(|i| format!("Unit{i:02} Alpha")).collect();
    let text = names
        .iter()
        .map(|n| format!("{n} is a team."))
        .collect::<Vec<_>>()
        .join(" ");
    let escalated = Arc::new(AtomicUsize::new(0));
    let esc = escalated.clone();
    let provider = MockModelProvider::new("mock").with_handler(move |req, _| {
        if req.system_prompt.starts_with("GROUNDED_ESCALATE") {
            let n = req.user_prompt.lines().filter(|l| l.contains('|')).count();
            esc.fetch_add(n, Ordering::SeqCst);
            return Ok((1..=n).map(|i| format!("K|{i}|Organization\n")).collect());
        }
        let p = &req.user_prompt;
        Ok((0..20)
            .map(|i| {
                let n = format!("Unit{i:02} Alpha");
                format!("E|e{i}|Squad|{n}|{}\n", sid(p, &n))
            })
            .collect())
    });
    let (engine, _) = engine_with(provider);
    let out = engine
        .extract_sync(
            text.as_bytes(),
            "t.txt".into(),
            Some("text/plain".into()),
            opts(OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    assert_eq!(escalated.load(Ordering::SeqCst), 2);
    assert_eq!(out["meta"]["route"], "escalated");
    assert_eq!(out["entities"].as_array().unwrap().len(), 2);
    let held = out["held"].as_array().unwrap();
    assert_eq!(
        held.iter()
            .filter(|h| h["reason"] == "escalation_cap")
            .count(),
        18
    );
}

#[tokio::test]
async fn image_ocr_spans_ground_facts_with_bbox() {
    let mut png = Vec::new();
    image::DynamicImage::new_rgb8(64, 32)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let (engine, _) = engine_with(MockModelProvider::new("mock").with_handler(|req, _| {
        assert!(req.system_prompt.starts_with("GROUNDED_EXTRACT_IMAGE"));
        assert_eq!(req.images.len(), 1);
        Ok("O|o1|4,4,50,10|Lumen Labs - Busan HQ\nE|e1|Organization|Lumen Labs|o1\nE|e2|Location|Busan|o1\nE|e3|Person|Arrow Guy|v\nR|LOCATED_IN|e1|e2|o1\n".into())
    }));
    let out = engine
        .extract_sync(
            &png,
            "board.png".into(),
            Some("image/png".into()),
            opts(OutputFormat::PropertyGraph),
        )
        .await
        .unwrap();
    let ents = out["entities"].as_array().unwrap();
    assert_eq!(ents.len(), 2);
    assert_eq!(ents[0]["provenance"][0]["bbox"], json!([4, 4, 50, 10]));
    assert_eq!(out["relations"].as_array().unwrap().len(), 1);
    assert!(out["held"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["name"] == "Arrow Guy" && h["reason"] == "inferred_only"));
}

#[tokio::test]
async fn cassette_replays_recordings_and_fails_loudly_on_miss() {
    let dir = tempfile::tempdir().unwrap();
    let live: Arc<dyn ModelProvider> = Arc::new(
        MockModelProvider::new("openrouter")
            .with_handler(|_, _| Ok("E|e1|Person|Mina Park|s1\n".into())),
    );
    let req = || CompletionRequest {
        max_tokens: None,
        modality: Modality::Text,
        system_prompt: "sys".into(),
        user_prompt: "[s1] Mina Park".into(),
        images: vec![],
        audio: None,
        json_schema: None,
        model_override: Some("google/gemini-2.5-flash-lite".into()),
        temperature: Some(0.0),
    };
    let rec = CassetteProvider::new(
        dir.path(),
        CassetteMode::Record { budget_usd: 1.0 },
        live.clone(),
    );
    let a = rec.complete(req()).await.unwrap();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

    let replay =
        CassetteProvider::new(dir.path(), CassetteMode::Replay, live).with_simulated_latency(false);
    let b = replay.complete(req()).await.unwrap();
    assert_eq!(a.content, b.content);
    let usage = replay.take_usage();
    assert_eq!(usage.calls, 1);
    assert!(usage.cost_usd > 0.0);

    let mut other = req();
    other.user_prompt.push('!');
    let err = replay.complete(other).await.unwrap_err().to_string();
    assert!(err.contains("cassette miss"), "{err}");
    assert_eq!(replay.take_usage().misses.len(), 1);
}

#[tokio::test]
async fn metrics_expose_grounded_counters() {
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
    let m = engine.metrics.render_prometheus();
    for name in [
        "ontology_evidence_verified_total",
        "ontology_facts_held_total{reason=\"evidence_not_found\"}",
        "ontology_route_total{route=\"small\"}",
        "ontology_chunk_cache_hit_ratio",
        "ontology_cost_usd_total",
    ] {
        assert!(m.contains(name), "missing {name}");
    }
    let held_line = m
        .lines()
        .find(|l| l.starts_with("ontology_facts_held_total{reason=\"evidence_not_found\"}"))
        .unwrap();
    assert!(!held_line.ends_with(" 0"));
}

#[tokio::test]
async fn output_formats_stay_backward_compatible() {
    let (engine, _) = engine_with(MockModelProvider::new("mock").with_handler(text_handler));
    for (fmt, keys) in [
        (
            OutputFormat::PropertyGraph,
            vec!["meta", "schema", "entities", "relations"],
        ),
        (OutputFormat::JsonLd, vec!["@context", "meta", "@graph"]),
        (
            OutputFormat::AutoOntologyMcp,
            vec![
                "meta", "source", "entities", "records", "concepts", "passages", "glossary",
            ],
        ),
    ] {
        let out: Value = engine
            .extract_sync(
                TEXT.as_bytes(),
                "doc.txt".into(),
                Some("text/plain".into()),
                opts(fmt),
            )
            .await
            .unwrap();
        for k in keys {
            assert!(out.get(k).is_some(), "{fmt:?} lost key {k}");
        }
        for k in [
            "input_modality",
            "schema_mode",
            "extraction_strategy",
            "cache_hit",
            "provider",
            "model_used",
            "elapsed_ms",
        ] {
            assert!(out["meta"].get(k).is_some(), "{fmt:?} meta lost {k}");
        }
    }
}

#[test]
fn grounded_v17_is_the_default_strategy_and_earlier_versions_stay_available() {
    assert_eq!(
        ExtractionOptions::default().extraction_strategy,
        "grounded_v17"
    );
    let reg = ontology_engine::pipeline::StrategyRegistry::default();
    assert_eq!(reg.get("").unwrap().name(), "grounded_v17");
    assert_eq!(reg.get("grounded_v16").unwrap().name(), "grounded_v16");
    assert_eq!(reg.get("grounded_v15").unwrap().name(), "grounded_v15");
    assert_eq!(reg.get("grounded_v14").unwrap().name(), "grounded_v14");
    assert_eq!(reg.get("grounded_v13").unwrap().name(), "grounded_v13");
    assert_eq!(reg.get("grounded_v12").unwrap().name(), "grounded_v12");
    assert_eq!(reg.get("grounded_v11").unwrap().name(), "grounded_v11");
    assert_eq!(reg.get("grounded_v10").unwrap().name(), "grounded_v10");
    assert_eq!(reg.get("grounded_v9").unwrap().name(), "grounded_v9");
    assert_eq!(reg.get("grounded_v8").unwrap().name(), "grounded_v8");
    assert_eq!(reg.get("grounded_v7").unwrap().name(), "grounded_v7");
    assert_eq!(reg.get("grounded_v6").unwrap().name(), "grounded_v6");
    assert_eq!(reg.get("grounded_v5").unwrap().name(), "grounded_v5");
    assert_eq!(reg.get("grounded_v4").unwrap().name(), "grounded_v4");
    assert_eq!(reg.get("grounded_v3").unwrap().name(), "grounded_v3");
    assert_eq!(reg.get("grounded_v2").unwrap().name(), "grounded_v2");
    assert_eq!(reg.get("map_reduce_v1").unwrap().name(), "map_reduce_v1");
}
