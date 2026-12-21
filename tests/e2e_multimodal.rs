use image::{ImageBuffer, ImageFormat, Rgba};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::process::Command;
use std::sync::Arc;

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::provider::mock::MockModelProvider;
use ontology_engine::schema::{
    EntityTypeDef, ExtractionOptions, OntologySchema, OutputFormat, PropertyDef, RelationTypeDef,
    SchemaMode,
};

fn sample_schema() -> OntologySchema {
    let mut person_props = BTreeMap::new();
    person_props.insert(
        "name".to_string(),
        PropertyDef {
            prop_type: "string".to_string(),
            required: true,
            description: Some("Full name".to_string()),
            enum_values: None,
            unit: None,
            aliases: Vec::new(),
        },
    );
    person_props.insert(
        "role".to_string(),
        PropertyDef {
            prop_type: "string".to_string(),
            required: false,
            description: Some("Role or title".to_string()),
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
            description: Some("Project name".to_string()),
            enum_values: None,
            unit: None,
            aliases: Vec::new(),
        },
    );
    project_props.insert(
        "language".to_string(),
        PropertyDef {
            prop_type: "string".to_string(),
            required: false,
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
                description: Some("Team member".to_string()),
                properties: person_props,
                keys: vec!["name".to_string()],
                synonyms: vec!["인물".to_string()],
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
                description: Some("Software project".to_string()),
                properties: project_props,
                keys: vec!["name".to_string()],
                synonyms: vec!["프로젝트".to_string()],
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
            name: "DESIGNS".to_string(),
            description: Some("Person designs Project".to_string()),
            source: "Person".to_string(),
            target: "Project".to_string(),
            properties: BTreeMap::new(),
            cardinality: None,
            key_columns: Vec::new(),
            key_name: None,
            label: None,
            separator: None,
        }],
        constraints: Vec::new(),
        saved_queries: Vec::new(),
    }
}

fn make_test_png() -> Vec<u8> {
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_pixel(128, 96, Rgba([40, 120, 220, 255]));
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .expect("encode png");
    buf
}

fn make_test_wav(duration_secs: u32) -> Vec<u8> {
    let sample_rate = 16000u32;
    let channels = 1u16;
    let bits_per_sample = 16u16;
    let num_samples = sample_rate * duration_secs;
    let mut pcm = Vec::with_capacity((num_samples * 2) as usize);
    for i in 0..num_samples {
        let t = (i as f32) / (sample_rate as f32);
        let sample = ((t * 440.0 * 2.0 * std::f32::consts::PI).sin() * 12000.0) as i16;
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    let byte_rate = sample_rate * (channels as u32) * (bits_per_sample as u32) / 8;
    let block_align = channels * (bits_per_sample / 8);
    let data_size = pcm.len() as u32;
    let riff_size = 36 + data_size;

    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(&pcm);
    out
}

fn make_test_mp4() -> Vec<u8> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let out_path = tmp.path().join("sample.mp4");
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=160x120:rate=5",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
            "-shortest",
            out_path.to_str().unwrap(),
        ])
        .status()
        .expect("invoke ffmpeg to generate test mp4");
    assert!(status.success(), "ffmpeg failed generating test mp4");
    std::fs::read(&out_path).expect("read generated mp4")
}

#[tokio::test]
async fn test_multimodal_four_types_e2e() {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(MockModelProvider::new("mock")), true);

    let cases: Vec<(&str, Vec<u8>, Option<String>, &str)> = vec![
        (
            "meeting.txt",
            "김철수 CTO가 Rust 기반 Ontology Engine을 설계합니다."
                .as_bytes()
                .to_vec(),
            Some("text/plain".to_string()),
            "text",
        ),
        (
            "diagram.png",
            make_test_png(),
            Some("image/png".to_string()),
            "image",
        ),
        (
            "voice.wav",
            make_test_wav(2),
            Some("audio/wav".to_string()),
            "audio",
        ),
        (
            "review.mp4",
            make_test_mp4(),
            Some("video/mp4".to_string()),
            "video",
        ),
    ];

    for (filename, data, ct, expected_modality) in cases {
        let opts = ExtractionOptions {
            schema_mode: SchemaMode::Hybrid,
            output_format: OutputFormat::PropertyGraph,
            ontology_schema: Some(sample_schema()),
            // map_reduce_v1's JSON contract, answered by the JSON mock.
            extraction_strategy: "map_reduce_v1".into(),
            ..Default::default()
        };

        let result = engine
            .extract_sync(&data, filename.to_string(), ct, opts)
            .await
            .unwrap_or_else(|e| panic!("E2E failed for {filename}: {e}"));

        assert_eq!(result["meta"]["input_modality"], expected_modality);
        let entities = result["entities"].as_array().expect("entities array");
        let relations = result["relations"].as_array().expect("relations array");
        assert!(!entities.is_empty(), "expected entities for {filename}");
        assert!(!relations.is_empty(), "expected relations for {filename}");

        for ent in entities {
            let provs = ent["provenance"].as_array().expect("entity provenance");
            assert!(
                !provs.is_empty(),
                "missing provenance on entity in {filename}"
            );
            assert_eq!(provs[0]["modality"], expected_modality);
            // A fact read from the file's embedded metadata (the encoder tag ffmpeg writes
            // into the MP4, EXIF, ID3) cites the tag's box path, not a frame or a time: the
            // tag covers the whole file.
            if let Some(pointer) = provs[0]["pointer"].as_str() {
                assert_eq!(provs[0]["file"], filename);
                assert!(
                    provs.iter().all(|p| p["verified"] == true),
                    "metadata fact in {filename} must be verified: {ent}"
                );
                assert!(
                    pointer.contains(':'),
                    "metadata pointer in {filename} names its container: {pointer}"
                );
                assert_eq!(ent["lineage"]["accepted_by"], "symbolic_parser");
                continue;
            }
            match expected_modality {
                "text" => {
                    assert!(provs[0]["char_start"].is_u64());
                    assert!(provs[0]["char_end"].is_u64());
                }
                "image" => {
                    assert!(provs[0]["frame_index"].is_u64());
                }
                "audio" => {
                    assert!(provs[0]["start_ms"].is_u64());
                    assert!(provs[0]["end_ms"].is_u64());
                }
                "video" => {
                    assert!(provs[0]["frame_index"].is_u64());
                    assert!(provs[0]["start_ms"].is_u64());
                    assert!(provs[0]["end_ms"].is_u64());
                }
                _ => unreachable!(),
            }
        }
        for rel in relations {
            let provs = rel["provenance"].as_array().expect("relation provenance");
            assert!(
                !provs.is_empty(),
                "missing provenance on relation in {filename}"
            );
            assert_eq!(provs[0]["modality"], expected_modality);
        }
    }
}

#[tokio::test]
async fn test_schema_modes_and_output_formats() {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    let mock = MockModelProvider::new("mock").with_handler(|req, _idx| {
        if req.system_prompt.contains("SCHEMA_INDUCTION") {
            return Ok(json!({
                "entity_types": [
                    {
                        "name": "Person",
                        "description": "Individual",
                        "properties": { "name": { "type": "string", "required": true } }
                    },
                    {
                        "name": "Project",
                        "description": "Initiative",
                        "properties": { "name": { "type": "string", "required": true } }
                    }
                ],
                "relation_types": [
                    { "name": "DESIGNS", "source": "Person", "target": "Project" }
                ]
            })
            .to_string());
        }
        if req.system_prompt.contains("SELF_REPAIR") {
            return Ok(json!({
                "drop_entity_ids": ["ent_3"],
                "drop_relation_ids": ["rel_2"]
            })
            .to_string());
        }
        Ok(json!({
            "entities": [
                {
                    "id": "e1",
                    "type": "Person",
                    "properties": { "name": "김철수", "role": "CTO" },
                    "evidence": "김철수 CTO가 설계합니다."
                },
                {
                    "id": "e2",
                    "type": "Project",
                    "properties": { "name": "Ontology Engine", "language": "Rust" },
                    "evidence": "Rust 기반 Ontology Engine"
                },
                {
                    "id": "e3",
                    "type": "ExternalService",
                    "properties": { "name": "OpenRouter" },
                    "evidence": "OpenRouter를 기본 라우터로 사용"
                }
            ],
            "relations": [
                {
                    "id": "r1",
                    "type": "DESIGNS",
                    "source_id": "e1",
                    "target_id": "e2",
                    "evidence": "김철수 CTO가 Ontology Engine을 설계"
                },
                {
                    "id": "r2",
                    "type": "USES_SERVICE",
                    "source_id": "e2",
                    "target_id": "e3",
                    "evidence": "Ontology Engine은 OpenRouter를 사용"
                }
            ]
        })
        .to_string())
    });
    engine.register_provider(Arc::new(mock), true);

    let text =
        "김철수 CTO가 Rust 기반 Ontology Engine을 설계하며 OpenRouter를 사용합니다.".as_bytes();

    // 1. Strict mode + property_graph: ExternalService & USES_SERVICE must be discarded, no proposed_extensions
    let strict_res = engine
        .extract_sync(
            text,
            "strict.txt".to_string(),
            Some("text/plain".to_string()),
            ExtractionOptions {
                schema_mode: SchemaMode::Strict,
                output_format: OutputFormat::PropertyGraph,
                ontology_schema: Some(sample_schema()),
                // map_reduce_v1's JSON contract, answered by the JSON mock.
                extraction_strategy: "map_reduce_v1".into(),
                ..Default::default()
            },
        )
        .await
        .expect("strict extraction");

    let strict_types: Vec<&str> = strict_res["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert!(!strict_types.contains(&"ExternalService"));
    assert!(strict_res.get("proposed_extensions").is_none());

    // 2. Hybrid mode + json_ld: ExternalService goes to proposed_extensions, @context & @graph present
    let hybrid_pg = engine
        .extract_sync(
            text,
            "hybrid.txt".to_string(),
            Some("text/plain".to_string()),
            ExtractionOptions {
                schema_mode: SchemaMode::Hybrid,
                output_format: OutputFormat::PropertyGraph,
                ontology_schema: Some(sample_schema()),
                // map_reduce_v1's JSON contract, answered by the JSON mock.
                extraction_strategy: "map_reduce_v1".into(),
                ..Default::default()
            },
        )
        .await
        .expect("hybrid property_graph");

    let ext_entities = hybrid_pg["proposed_extensions"]["entity_types"]
        .as_array()
        .expect("proposed_extensions.entity_types");
    assert!(ext_entities
        .iter()
        .any(|et| et["name"] == "ExternalService"));

    let jsonld_res = engine
        .extract_sync(
            text,
            "hybrid.txt".to_string(),
            Some("text/plain".to_string()),
            ExtractionOptions {
                schema_mode: SchemaMode::Hybrid,
                output_format: OutputFormat::JsonLd,
                ontology_schema: Some(sample_schema()),
                // map_reduce_v1's JSON contract, answered by the JSON mock.
                extraction_strategy: "map_reduce_v1".into(),
                ..Default::default()
            },
        )
        .await
        .expect("json_ld");
    assert!(jsonld_res["@context"].is_object());
    assert!(!jsonld_res["@graph"].as_array().unwrap().is_empty());

    // 3. Auto mode + auto_ontology_mcp: verifies auto-ontology-mcp Knowledge Store compatibility
    let mcp_res = engine
        .extract_sync(
            text,
            "review.txt".to_string(),
            Some("text/plain".to_string()),
            ExtractionOptions {
                schema_mode: SchemaMode::Auto,
                output_format: OutputFormat::AutoOntologyMcp,
                ontology_schema: None,
                source_title: Some("Architecture Review".to_string()),
                source_author: Some("김철수".to_string()),
                // map_reduce_v1's JSON contract, answered by the JSON mock.
                extraction_strategy: "map_reduce_v1".into(),
                ..Default::default()
            },
        )
        .await
        .expect("auto_ontology_mcp");

    assert_eq!(mcp_res["source"]["title"], "Architecture Review");
    assert_eq!(mcp_res["source"]["kind"], "text");

    let entity_defs = mcp_res["entities"].as_array().expect("mcp entities");
    assert!(!entity_defs.is_empty());
    let valid_col_types = ["text", "integer", "number", "date", "datetime", "boolean"];
    for ed in entity_defs {
        assert!(ed["table"].is_string());
        assert!(ed["keys"].is_array());
        for col in ed["columns"].as_array().unwrap() {
            let ct = col["type"].as_str().unwrap();
            assert!(
                valid_col_types.contains(&ct) || ct.starts_with("ref:"),
                "unexpected column type: {ct}"
            );
        }
    }

    let records = mcp_res["records"].as_array().expect("mcp records");
    assert!(!records.is_empty());
    assert_eq!(records[0]["on_conflict"], "update");
    assert_eq!(records[0]["create_missing_refs"], true);
    let first_row = &records[0]["records"][0];
    assert!(first_row["_locator"].is_string());
    assert!(first_row["_evidence"].is_string());

    let concepts = mcp_res["concepts"].as_array().expect("mcp concepts");
    assert!(!concepts.is_empty());
    let has_snake_case_rel = concepts.iter().any(|c| {
        c["relations"]
            .as_array()
            .map(|rs| rs.iter().any(|r| r["relation"] == "designs"))
            .unwrap_or(false)
    });
    assert!(
        has_snake_case_rel,
        "expected snake_case relation 'designs' in concepts"
    );

    assert!(mcp_res["passages"].is_array());
    assert!(mcp_res["glossary"].is_array());
}
