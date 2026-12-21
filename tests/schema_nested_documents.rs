//! A nested JSON, YAML, XML or TOML document read under the caller's schema keeps what a
//! CSV under the same schema keeps: every row of every sibling array becomes an entity, a
//! reference field (`customer`) and a parent-child nesting become the schema relation
//! (`PLACED_BY`), values are coerced to the declared types, and a value that does not
//! read is held with a warning. Offline, no API key.
#![cfg(feature = "documents")]

use std::sync::Arc;

use serde_json::{json, Value};

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::{ExtractionOptions, OutputFormat, SchemaMode};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/schema_nested");

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{DIR}/{name}")).unwrap()
}

/// The property graph of fixture `name` read under `schema` in `mode`, and the input text.
async fn extract(name: &str, schema: &str, mode: SchemaMode) -> (Value, String) {
    let schema = ontology_engine::cli::load_schema_with_warnings(std::path::Path::new(&format!(
        "{DIR}/{schema}"
    )))
    .unwrap()
    .0;
    let options = ExtractionOptions {
        schema_mode: mode,
        ontology_schema: Some(schema),
        ..Default::default()
    };
    run(name, options).await
}

async fn run(name: &str, options: ExtractionOptions) -> (Value, String) {
    let text = fixture(name);
    let ct = ontology_engine::cli::content_type_for(std::path::Path::new(name));
    let options = ExtractionOptions {
        output_format: OutputFormat::PropertyGraph,
        ..options
    };
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    let doc: Value = engine
        .extract_sync(
            text.as_bytes(),
            name.to_string(),
            ct.map(str::to_string),
            options,
        )
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    (doc, text)
}

fn of_type<'a>(doc: &'a Value, ty: &str) -> Vec<&'a Value> {
    doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == ty)
        .collect()
}

fn order<'a>(doc: &'a Value, no: &str) -> &'a Value {
    of_type(doc, "Order")
        .into_iter()
        .find(|e| e["properties"]["order_no"] == no)
        .unwrap_or_else(|| panic!("no Order {no} in {doc:#}"))
}

fn relations<'a>(doc: &'a Value, ty: &str) -> Vec<&'a Value> {
    doc["relations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["type"] == ty)
        .collect()
}

fn warnings(doc: &Value) -> Vec<String> {
    doc["meta"]["warnings"]
        .as_array()
        .map(|w| {
            w.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn held(doc: &Value) -> Vec<&Value> {
    doc["held"]
        .as_array()
        .map(|h| h.iter().collect())
        .unwrap_or_default()
}

/// Every kept entity's and relation's evidence is a verbatim piece of the input.
fn assert_grounded(doc: &Value, text: &str, label: &str) {
    for kind in ["entities", "relations"] {
        for f in doc[kind].as_array().unwrap() {
            for p in f["provenance"].as_array().unwrap() {
                let ev = p["evidence"].as_str().unwrap();
                assert!(
                    text.contains(ev),
                    "{label}: evidence {ev:?} not in the input"
                );
            }
        }
    }
}

/// `PLACED_BY` from each Order to the Customer named Ann.
fn assert_placed_by_ann(doc: &Value, orders: &[&str], label: &str) {
    let ann = of_type(doc, "Customer");
    assert_eq!(ann.len(), 1, "{label}: one Customer: {doc:#}");
    assert_eq!(ann[0]["properties"]["name"], "Ann", "{label}");
    assert_eq!(ann[0]["properties"]["email"], "a@x.com", "{label}");
    let placed = relations(doc, "PLACED_BY");
    assert_eq!(placed.len(), orders.len(), "{label}: {placed:#?}");
    for no in orders {
        let o = order(doc, no);
        assert!(
            placed
                .iter()
                .any(|r| r["source_id"] == o["id"] && r["target_id"] == ann[0]["id"]),
            "{label}: no PLACED_BY {no} -> Ann in {placed:#?}"
        );
    }
}

#[tokio::test]
async fn sibling_arrays_keep_every_row_and_link_the_reference_field() {
    for name in ["siblings.json", "siblings.yaml", "siblings.toml"] {
        for mode in [SchemaMode::Strict, SchemaMode::Hybrid] {
            let label = format!("{name} {mode:?}");
            let (doc, text) = extract(name, "schema.yaml", mode).await;
            assert_eq!(of_type(&doc, "Order").len(), 2, "{label}: {doc:#}");
            assert_eq!(order(&doc, "O-1")["properties"]["total"], 5.0, "{label}");
            assert_eq!(order(&doc, "O-2")["properties"]["total"], 12.5, "{label}");
            assert_eq!(
                order(&doc, "O-1")["properties"]["placed_on"],
                "2026-01-05",
                "{label}"
            );
            // Only O-1 names a customer.
            assert_placed_by_ann(&doc, &["O-1"], &label);
            assert!(held(&doc).is_empty(), "{label}: {:#?}", held(&doc));
            assert!(warnings(&doc).is_empty(), "{label}: {:?}", warnings(&doc));
            assert_grounded(&doc, &text, &label);
        }
    }
}

#[tokio::test]
async fn nesting_becomes_the_schema_relation_in_strict_mode() {
    for name in ["nested.json", "nested.yaml", "nested.xml"] {
        let (doc, text) = extract(name, "schema.yaml", SchemaMode::Strict).await;
        assert_eq!(of_type(&doc, "Order").len(), 2, "{name}: {doc:#}");
        assert_placed_by_ann(&doc, &["O-1", "O-2"], name);
        assert!(relations(&doc, "HAS_ORDER").is_empty(), "{name}");
        for h in held(&doc) {
            assert_ne!(h["type"], "HAS_ORDER", "{name}: {h:#}");
            assert_ne!(h["reason"], "type_conflict", "{name}: {h:#}");
        }
        assert_grounded(&doc, &text, name);
    }
}

#[tokio::test]
async fn nesting_is_not_proposed_as_a_new_relation_in_hybrid_mode() {
    for name in ["nested.json", "nested.yaml", "nested.xml"] {
        let (doc, text) = extract(name, "schema.yaml", SchemaMode::Hybrid).await;
        assert_placed_by_ann(&doc, &["O-1", "O-2"], name);
        assert!(relations(&doc, "HAS_ORDER").is_empty(), "{name}");
        let proposed = doc["proposed_extensions"]["relation_types"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(proposed.is_empty(), "{name}: {proposed:#?}");
        assert_grounded(&doc, &text, name);
    }
}

#[tokio::test]
async fn two_fitting_relations_keep_the_edge_as_read_with_a_warning() {
    let (strict, _) = extract(
        "nested.json",
        "schema_two_relations.yaml",
        SchemaMode::Strict,
    )
    .await;
    assert!(relations(&strict, "PLACED_BY").is_empty());
    assert!(relations(&strict, "BILLED_TO").is_empty());
    let conflicts: Vec<&Value> = held(&strict)
        .into_iter()
        .filter(|h| h["type"] == "HAS_ORDER" && h["reason"] == "type_conflict")
        .collect();
    assert_eq!(conflicts.len(), 2, "{:#?}", held(&strict));
    let line = "2 HAS_ORDER edge(s) from Customer to Order fit several schema relations (PLACED_BY (reversed), BILLED_TO (reversed)); left as read";
    assert!(
        warnings(&strict).iter().any(|w| w == line),
        "{:?}",
        warnings(&strict)
    );

    let (hybrid, _) = extract(
        "nested.json",
        "schema_two_relations.yaml",
        SchemaMode::Hybrid,
    )
    .await;
    assert_eq!(relations(&hybrid, "HAS_ORDER").len(), 2);
    let proposed = &hybrid["proposed_extensions"]["relation_types"];
    assert_eq!(proposed[0]["name"], "HAS_ORDER", "{proposed:#}");
    assert!(
        warnings(&hybrid).iter().any(|w| w == line),
        "{:?}",
        warnings(&hybrid)
    );
}

#[tokio::test]
async fn nested_values_take_the_declared_types() {
    for name in ["nested.json", "nested.yaml", "nested.xml"] {
        for mode in [SchemaMode::Strict, SchemaMode::Hybrid] {
            let label = format!("{name} {mode:?}");
            let (doc, _) = extract(name, "schema.yaml", mode).await;
            let (o1, o2) = (order(&doc, "O-1"), order(&doc, "O-2"));
            assert_eq!(o1["properties"]["total"], 12.5, "{label}");
            assert!(o2["properties"]["total"].is_number(), "{label}: {o2:#}");
            assert_eq!(o2["properties"]["total"], 7.0, "{label}");
            assert_eq!(o1["properties"]["placed_on"], "2026-01-05", "{label}");
            assert!(
                o2["properties"].get("placed_on").is_none(),
                "{label}: {o2:#}"
            );
            let date: Vec<&Value> = held(&doc)
                .into_iter()
                .filter(|h| h["detail"]["property"] == "placed_on")
                .collect();
            assert_eq!(date.len(), 1, "{label}: {:#?}", held(&doc));
            assert_eq!(date[0]["reason"], "schema_violation", "{label}");
            assert_eq!(date[0]["detail"]["value"], "2026-02-30", "{label}");
            assert_eq!(date[0]["detail"]["why"], "invalid_date", "{label}");
            assert!(
                warnings(&doc)
                    .iter()
                    .any(|w| w == "Order.placed_on: 1 value(s) not read as date (invalid_date)"),
                "{label}: {:?}",
                warnings(&doc)
            );
        }
    }
}

#[tokio::test]
async fn strict_orders_carry_no_made_up_name() {
    for name in ["nested.json", "nested.yaml", "nested.xml"] {
        let (doc, _) = extract(name, "schema.yaml", SchemaMode::Strict).await;
        for o in of_type(&doc, "Order") {
            assert!(o["properties"].get("name").is_none(), "{name}: {o:#}");
        }
        // A name the source states stays.
        assert_eq!(
            of_type(&doc, "Customer")[0]["properties"]["name"],
            "Ann",
            "{name}"
        );
    }
}

/// A field or an edge whose name says how two objects are joined is never renamed to the
/// only relation the schema has between their types: that would state a false fact.
#[tokio::test]
async fn a_stated_relation_is_not_renamed_and_a_repeated_one_is_one_fact() {
    let (doc, text) = extract("references.json", "schema.yaml", SchemaMode::Strict).await;
    let placed: Vec<(&str, &str)> = relations(&doc, "PLACED_BY")
        .into_iter()
        .map(|r| {
            let of = |id: &Value, key: &str| {
                doc["entities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e["id"] == *id)
                    .unwrap()["properties"][key]
                    .as_str()
                    .unwrap()
            };
            (of(&r["source_id"], "order_no"), of(&r["target_id"], "name"))
        })
        .collect();
    // O-1 sits inside Ann and names her too; O-3 is approved by Bo, not placed by him.
    assert_eq!(placed, [("O-1", "Ann"), ("O-2", "Bo")], "{doc:#}");
    let approved: Vec<&Value> = held(&doc)
        .into_iter()
        .filter(|h| h["type"] == "APPROVED_BY")
        .collect();
    assert_eq!(approved.len(), 1, "{:#?}", held(&doc));
    assert_eq!(approved[0]["reason"], "type_conflict");
    assert_grounded(&doc, &text, "references.json");

    let (graph, _) = extract("stated_edge.dot", "schema.yaml", SchemaMode::Strict).await;
    assert!(relations(&graph, "PLACED_BY").is_empty(), "{graph:#}");
    assert_eq!(held(&graph)[0]["type"], "REFUSED_BY", "{graph:#}");
}

#[tokio::test]
async fn a_value_without_a_source_position_is_warned_about() {
    let (doc, _) = extract("unlocated.json", "schema.yaml", SchemaMode::Strict).await;
    assert!(order(&doc, "O-2")["properties"].get("total").is_none());
    assert!(
        warnings(&doc)
            .iter()
            .any(|w| w.starts_with("table: 1 value not read")),
        "{:?}",
        warnings(&doc)
    );
}

/// Without a schema the same documents read exactly as they did before a schema could map
/// them: `without_schema.expected.json` holds the output of the engine at `b2099296`.
#[tokio::test]
async fn output_without_a_schema_is_unchanged() {
    let expected: Value = serde_json::from_str(&fixture("without_schema.expected.json")).unwrap();
    let expected = expected.as_object().unwrap();
    assert_eq!(expected.len(), 6);
    let evidence = |f: &Value| -> Value {
        f["provenance"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["evidence"].clone())
            .collect()
    };
    for (name, want) in expected {
        let (doc, _) = run(name, ExtractionOptions::default()).await;
        let entities: Value = doc["entities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                json!({"id": e["id"], "type": e["type"], "properties": e["properties"], "evidence": evidence(e)})
            })
            .collect();
        let relations: Value = doc["relations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                json!({"type": r["type"], "source_id": r["source_id"], "target_id": r["target_id"], "evidence": evidence(r)})
            })
            .collect();
        assert_eq!(entities, want["entities"], "{name}");
        assert_eq!(relations, want["relations"], "{name}");
    }
}

#[tokio::test]
async fn zip_with_nested_json_and_aliased_csv_reads_each_via_its_deterministic_path() {
    use ontology_engine::provider::mock::MockModelProvider;
    use ontology_engine::schema::OntologySchema;
    use std::io::Write as _;
    use std::sync::atomic::Ordering;

    let schema: OntologySchema = serde_yaml::from_str(
        r#"
entity_types:
  - name: Customer
    keys: [email]
    properties:
      email: { type: string, required: true }
      name: { type: string }
  - name: Order
    keys: [order_no]
    properties:
      order_no: { type: string, required: true, aliases: [Invoice No] }
      total: { type: number, aliases: [Amount] }
      placed_on: { type: date, aliases: [Order Date] }
relation_types:
  - { name: PLACED_BY, source: Order, target: Customer, cardinality: many_to_one }
"#,
    )
    .unwrap();

    let nested = fixture("nested.json");
    let csv = "Invoice No,Amount,Order Date,Customer\n\
               O-3,\"$19.25\",2026-01-12,a@x.com\n\
               O-4,not_a_number,2026-01-15,a@x.com\n";

    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("nested.json", opts).unwrap();
        zw.write_all(nested.as_bytes()).unwrap();
        zw.start_file("orders.csv", opts).unwrap();
        zw.write_all(csv.as_bytes()).unwrap();
        zw.finish().unwrap();
    }
    let zip_bytes = buf.into_inner();

    for mode in [SchemaMode::Strict, SchemaMode::Hybrid] {
        let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
        let mock = MockModelProvider::new("mock");
        let calls = mock.call_counter();
        engine.register_provider(Arc::new(mock), true);

        let doc: Value = engine
            .extract_sync(
                &zip_bytes,
                "bundle.zip".to_string(),
                Some("application/zip".to_string()),
                ExtractionOptions {
                    schema_mode: mode,
                    output_format: OutputFormat::PropertyGraph,
                    ontology_schema: Some(schema.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let label = format!("bundle.zip {mode:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 0, "{label}: model was called");
        assert_eq!(doc["meta"]["ai_calls"], 0, "{label}: {}", doc["meta"]);
        assert_eq!(
            doc["meta"]["route"], "deterministic",
            "{label}: {}",
            doc["meta"]
        );

        // Customer Ann from nested.json and Customer reference a@x.com from orders.csv merge into one.
        assert_eq!(of_type(&doc, "Customer").len(), 1, "{label}: {doc:#}");
        assert_placed_by_ann(&doc, &["O-1", "O-2", "O-3", "O-4"], &label);

        // nested.json went through tree_induce: JSON Pointer provenance and invalid date held.
        let o1 = order(&doc, "O-1");
        assert_eq!(o1["properties"]["total"], 12.5, "{label}");
        assert!(
            o1["provenance"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["file"] == "nested.json"
                    && p["pointer"]
                        .as_str()
                        .is_some_and(|ptr| ptr.starts_with("/customers/0/orders/0"))),
            "{label}: {o1:#}"
        );

        // orders.csv went through record_table: header aliases matched, currency parsed, bad number held.
        let o3 = order(&doc, "O-3");
        assert_eq!(o3["properties"]["total"], 19.25, "{label}");
        assert_eq!(o3["properties"]["placed_on"], "2026-01-12", "{label}");
        assert!(
            o3["provenance"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["file"] == "orders.csv"
                    && p["char_start"].is_u64()
                    && p["evidence"]
                        .as_str()
                        .is_some_and(|ev| ev.contains("\"$19.25\""))),
            "{label}: {o3:#}"
        );
        let o4 = order(&doc, "O-4");
        assert!(o4["properties"].get("total").is_none(), "{label}: {o4:#}");

        let held_props = held(&doc);
        assert!(
            held_props
                .iter()
                .any(|h| h["detail"]["property"] == "placed_on"
                    && h["detail"]["value"] == "2026-02-30"
                    && h["provenance"]["file"] == "nested.json"),
            "{label}: {held_props:#?}"
        );
        assert!(
            held_props.iter().any(|h| h["detail"]["property"] == "total"
                && h["detail"]["value"] == "not_a_number"
                && h["provenance"]["file"] == "orders.csv"),
            "{label}: {held_props:#?}"
        );
    }
}
