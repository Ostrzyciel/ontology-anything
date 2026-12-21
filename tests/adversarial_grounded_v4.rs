//! Adversarial counterexamples for `grounded_v4` (OA-55 follow-up, OA-57):
//! 1. Closure provenance must cite only the premises of each derived relation.
//! 2. Markdown documents with tables AND residual prose must run the prose through v4.
//! 3. A pronoun alias (`He`) must never ground an otherwise hallucinated entity.
//! 4. A symbolic anchor introduced earlier in the document resolves pronominal
//!    coreference in the first residual sentence (doc-global vs batch-local index).
//! 5. A Korean given name ending in `모` is not mistaken for the anonymizing suffix.

use async_trait::async_trait;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::error::Result;
use ontology_engine::ir::Modality;
use ontology_engine::pipeline::grounded_v4::closure::{compute_closure, ClosureTriple};
use ontology_engine::pipeline::grounded_v4::{GroundedV4Config, GroundedV4Strategy};
use ontology_engine::provider::{
    CompletionRequest, CompletionResponse, ModelProvider, ProviderCapabilities,
};
use ontology_engine::schema::{
    EntityTypeDef, ExtractionOptions, OntologySchema, OutputFormat, PropertyDef, RelationTypeDef,
    SchemaMode,
};

type Responder = dyn Fn(&CompletionRequest) -> String + Send + Sync;

/// Records every prompt and answers through a closure that can read the prompt
/// (e.g. to pick the anchor id the engine assigned to a symbolic entity).
struct RecordingProvider {
    prompts: Arc<Mutex<Vec<String>>>,
    respond: Box<Responder>,
}

#[async_trait]
impl ModelProvider for RecordingProvider {
    fn name(&self) -> &str {
        "adv_v4"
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

    async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse> {
        self.prompts
            .lock()
            .unwrap()
            .push(format!("{}\n{}", req.system_prompt, req.user_prompt));
        Ok(CompletionResponse {
            truncated: false,
            content: (self.respond)(&req),
            model_used: "google/gemini-3-flash-preview".to_string(),
            prompt_tokens: 100,
            cached_tokens: 0,
            completion_tokens: 50,
            reported_cost_usd: None,
        })
    }
}

fn schema() -> OntologySchema {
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
    let ent = |n: &str| EntityTypeDef {
        iri: None,
        iri_source: None,
        same_as: Vec::new(),
        subclass_of: None,
        name: n.into(),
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
    };
    let rel = |n: &str, s: &str, t: &str| RelationTypeDef {
        aliases: Vec::new(),
        roles: Default::default(),
        iri: None,
        iri_source: None,
        same_as: Vec::new(),
        subclass_of: None,
        disjoint_with: Vec::new(),
        name: n.into(),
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
        entity_types: vec![ent("Person"), ent("Organization"), ent("Location")],
        relation_types: vec![
            rel("LOCATED_IN", "Organization", "Location"),
            rel("WITHIN", "Location", "Location"),
            rel("EDUCATED_AT", "Person", "Organization"),
            rel("WORKS_FOR", "Person", "Organization"),
        ],
        constraints: vec![],
        saved_queries: Vec::new(),
    }
}

async fn run(
    text: &str,
    file: &str,
    mime: &str,
    symbolic: bool,
    respond: Box<Responder>,
) -> (Value, Vec<String>) {
    let mut cfg = EngineConfig::default();
    cfg.cache.max_entries = 0;
    let engine = Arc::new(OntologyEngine::new(cfg).unwrap());
    let prompts = Arc::new(Mutex::new(Vec::new()));
    engine.register_provider(
        Arc::new(RecordingProvider {
            prompts: prompts.clone(),
            respond,
        }),
        true,
    );
    engine.register_strategy(Arc::new(GroundedV4Strategy::new(GroundedV4Config {
        enable_symbolic_fast_path: symbolic,
        enable_chunk_cache: false,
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
        ontology_schema: Some(schema()),
        source_title: Some(file.into()),
        source_author: None,
        pin_models: false,
        known_entities: Vec::new(),
        schema_warnings: Vec::new(),
        check_direction: false,
        ..Default::default()
    };
    let out = engine
        .extract_sync(text.as_bytes(), file.into(), Some(mime.into()), opts)
        .await
        .unwrap();
    let p = prompts.lock().unwrap().clone();
    (out, p)
}

fn names(out: &Value) -> Vec<String> {
    out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["properties"]["name"].as_str().map(String::from))
        .collect()
}

fn rel_triples(out: &Value) -> Vec<(String, String, String)> {
    let id_to_name: BTreeMap<String, String> = out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["id"].as_str().unwrap().to_string(),
                e["properties"]["name"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    out["relations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["type"].as_str().unwrap().to_string(),
                id_to_name[r["source_id"].as_str().unwrap()].clone(),
                id_to_name[r["target_id"].as_str().unwrap()].clone(),
            )
        })
        .collect()
}

#[test]
fn adv_closure_derived_relation_cites_only_its_own_premises_not_last_provenance_index() {
    // Index 4 (the last existing relation) is an unrelated WORKS_FOR. The old closure
    // clamped every derived-from-derived premise to `existing.len() - 1`, so a WITHIN
    // chain of length 3 cited this WORKS_FOR as its evidence.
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
            rel_ty: "WITHIN".into(),
            src: 3,
            dst: 4,
        },
        ClosureTriple {
            rel_ty: "LOCATED_IN".into(),
            src: 0,
            dst: 1,
        },
        ClosureTriple {
            rel_ty: "WORKS_FOR".into(),
            src: 5,
            dst: 6,
        },
    ];
    let derived = compute_closure(&schema(), &existing);
    assert!(!derived.is_empty());
    for (t, premises) in &derived {
        assert!(!premises.is_empty(), "derived {t:?} has no premises");
        for &p in premises {
            assert_ne!(
                p, 4,
                "derived {t:?} received provenance index 4 (unrelated WORKS_FOR)"
            );
            assert!(
                p < existing.len(),
                "derived {t:?} cites out-of-range premise {p}"
            );
        }
    }
    let premises_of = |rel: &str, s: usize, d: usize| -> Vec<usize> {
        derived
            .iter()
            .find(|(t, _)| t.rel_ty == rel && t.src == s && t.dst == d)
            .map(|(_, p)| p.clone())
            .unwrap_or_else(|| panic!("missing derived {rel}({s},{d})"))
    };
    assert_eq!(premises_of("WITHIN", 1, 3), vec![0, 1]);
    assert_eq!(premises_of("WITHIN", 1, 4), vec![0, 1, 2]);
    assert_eq!(premises_of("LOCATED_IN", 0, 2), vec![0, 3]);
    assert_eq!(premises_of("LOCATED_IN", 0, 4), vec![0, 1, 2, 3]);
}

#[tokio::test]
async fn adv_closure_provenance_end_to_end_carries_chain_evidence_only() {
    let text = "\
        Acme Labs is located in Vancouver.\n\
        Vancouver lies within British Columbia.\n\
        British Columbia lies within Canada.\n\
        Canada lies within North America.\n\
        Mina Park works for Zeta Corp.";
    let resp = "\
        E|e1|Organization|Acme Labs|s1\n\
        E|e2|Location|Vancouver|s1\n\
        E|e3|Location|British Columbia|s2\n\
        E|e4|Location|Canada|s3\n\
        E|e5|Location|North America|s4\n\
        E|e6|Person|Mina Park|s5\n\
        E|e7|Organization|Zeta Corp|s5\n\
        R|LOCATED_IN|e1|e2|s1\n\
        R|WITHIN|e2|e3|s2\n\
        R|WITHIN|e3|e4|s3\n\
        R|WITHIN|e4|e5|s4\n\
        R|WORKS_FOR|e6|e7|s5\n";
    let (out, _) = run(
        text,
        "chain.txt",
        "text/plain",
        false,
        Box::new(move |_| resp.to_string()),
    )
    .await;
    let id_to_name: BTreeMap<&str, &str> = out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["id"].as_str().unwrap(),
                e["properties"]["name"].as_str().unwrap(),
            )
        })
        .collect();
    let derived = out["relations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| {
            r["type"] == "WITHIN"
                && id_to_name[r["source_id"].as_str().unwrap()] == "Vancouver"
                && id_to_name[r["target_id"].as_str().unwrap()] == "North America"
        })
        .expect("closure should derive WITHIN(Vancouver, North America)");
    for p in derived["provenance"].as_array().unwrap() {
        let ev = p["evidence"].as_str().unwrap_or("");
        assert!(
            !ev.contains("Zeta Corp"),
            "derived WITHIN cites unrelated WORKS_FOR evidence: {ev}"
        );
    }
}

/// Answers the header-mapping call (`employee` = Person, `company` = Organization,
/// linked by WORKS_FOR) and returns `prose` for the text-extraction call.
fn markdown_responder(prose: &'static str) -> Box<Responder> {
    Box::new(move |req: &CompletionRequest| {
        if req.system_prompt.contains("GROUNDED_MAP_HEADERS") {
            "TABLE 1\nM|0|Person\nM|1|Organization\nL|WORKS_FOR|0|1\n".to_string()
        } else {
            prose.to_string()
        }
    })
}

const MD_DOC: &str = "\
# Team\n\
\n\
| employee | company |\n\
| --- | --- |\n\
| Mina Park | Lumen Labs |\n\
\n\
Last spring the quiet engineer Joon Lee quietly signed on with Orbit Dynamics after a long search.\n";

#[tokio::test]
async fn adv_markdown_with_table_and_prose_must_use_v4_prose_protocol() {
    let prose =
        "E|e1|Person|Joon Lee|s1\nE|e2|Organization|Orbit Dynamics|s1\nR|WORKS_FOR|e1|e2|s1\n";
    let (out, prompts) = run(
        MD_DOC,
        "team.md",
        "text/markdown",
        true,
        markdown_responder(prose),
    )
    .await;
    let text_prompts: Vec<&String> = prompts
        .iter()
        .filter(|p| p.contains("GROUNDED_EXTRACT_TEXT"))
        .collect();
    assert!(
        !text_prompts.is_empty() && text_prompts.iter().all(|p| p.contains("grounded-v4.1")),
        "expected residual prose in Markdown+table doc to run through grounded_v4 (grounded-v4.1), but got prompts: {:?}",
        prompts.iter().map(|p| p.chars().take(40).collect::<String>()).collect::<Vec<_>>()
    );
    assert_eq!(out["meta"]["extraction_strategy"], "grounded_v4");
    let rels = rel_triples(&out);
    // The table keeps its model-mapped row relation; the prose gets the v4 extraction.
    assert!(
        rels.contains(&("WORKS_FOR".into(), "Mina Park".into(), "Lumen Labs".into())),
        "table relation lost: {rels:?}"
    );
    assert!(
        rels.contains(&(
            "WORKS_FOR".into(),
            "Joon Lee".into(),
            "Orbit Dynamics".into()
        )),
        "prose relation lost: {rels:?}"
    );
}

#[tokio::test]
async fn adv_markdown_table_only_still_delegates_without_prose_calls() {
    let text = "\
| employee | company |\n\
| --- | --- |\n\
| Mina Park | Lumen Labs |\n";
    let (out, prompts) = run(
        text,
        "rows.md",
        "text/markdown",
        true,
        markdown_responder("NONE"),
    )
    .await;
    assert!(
        prompts.iter().all(|p| !p.contains("GROUNDED_EXTRACT_TEXT")),
        "table-only Markdown must not call the prose extractor"
    );
    assert!(rel_triples(&out).contains(&(
        "WORKS_FOR".into(),
        "Mina Park".into(),
        "Lumen Labs".into()
    )));
}

#[tokio::test]
async fn adv_pronoun_alias_fallback_must_not_ground_hallucinated_entity() {
    let text = "\
        Alice Brown founded Acme Corp.\n\
        He moved to the coast years later.";
    // `John Smith` occurs nowhere; only its pronoun alias `He` does.
    let resp = "\
        E|e1|Person|Alice Brown|s1\n\
        E|e2|Organization|Acme Corp|s1\n\
        E|e3|Person|John Smith|s2|alias=He\n\
        R|WORKS_FOR|e3|e2|s2\n";
    let (out, _) = run(
        text,
        "pron.txt",
        "text/plain",
        false,
        Box::new(move |_| resp.to_string()),
    )
    .await;
    let n = names(&out);
    assert!(
        !n.iter().any(|x| x == "He" || x == "John Smith"),
        "hallucinated Person with pronoun alias `He` must be held, not emitted as {n:?}"
    );
    let held = out["held"].as_array().unwrap();
    assert!(
        held.iter()
            .any(|h| h["kind"] == "entity" && h["name"] == "John Smith"),
        "held={held:?}"
    );
    assert!(n.contains(&"Alice Brown".to_string()));
}

#[tokio::test]
async fn adv_symbolic_anchor_coref_in_first_residual_sentence() {
    // s0 and s1 are covered by the symbolic fast path (Bob's first mention is doc sentence 1);
    // the residual pronoun sentence is local unit 0 of the LLM batch.
    let text = "\
        Alice Kim works for Acme Corp.\n\
        Bob Stone works for Lumen Labs.\n\
        He later earned his doctorate at Stanford University after a sabbatical.";
    let respond = |req: &CompletionRequest| -> String {
        let bob = req
            .user_prompt
            .lines()
            .find(|l| l.ends_with("|Person|Bob Stone"))
            .and_then(|l| l.split('|').next())
            .unwrap_or("A0")
            .to_string();
        format!("E|e1|Organization|Stanford University|s1\nR|EDUCATED_AT|{bob}|e1|s1\n")
    };
    let (out, prompts) = run(text, "anchor.txt", "text/plain", true, Box::new(respond)).await;
    assert!(
        prompts.iter().any(|p| p.contains("|Person|Bob Stone")),
        "Bob Stone should be a symbolic anchor; prompts={prompts:?}"
    );
    let rels = rel_triples(&out);
    assert!(
        rels.contains(&("EDUCATED_AT".into(), "Bob Stone".into(), "Stanford University".into())),
        "expected EDUCATED_AT relation from prior symbolic anchor Bob Stone to Stanford University in residual s1, got rels={rels:?}, held={:?}",
        out["held"]
    );
}

#[tokio::test]
async fn adv_korean_given_name_ending_in_mo_is_not_stripped() {
    let text = "이정모 교수가 강연을 했다.\n김모씨가 질문했다.";
    let resp = "E|e1|Person|이정모|s1\nE|e2|Person|김모씨|s2\n";
    let (out, _) = run(
        text,
        "ko.txt",
        "text/plain",
        false,
        Box::new(move |_| resp.to_string()),
    )
    .await;
    let n = names(&out);
    assert!(
        n.contains(&"이정모".to_string()),
        "given name 이정모 must be kept intact: {n:?}"
    );
    assert!(!n.contains(&"이정".to_string()));
    assert!(
        n.contains(&"김".to_string()),
        "anonymized 김모씨 still canonicalizes to 김: {n:?}"
    );
}
