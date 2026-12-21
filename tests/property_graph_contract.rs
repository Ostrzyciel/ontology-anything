//! The `property_graph` output is a contract with the tools that read it (Meta Ontology
//! Lean keeps `tests/fixtures/property_graph/example.json` as its copy). This file pins
//! that example's shape, the contract name and version in `meta`, where every `iri` came
//! from, the store names each entity type gets in auto-ontology-mcp (the same as the
//! `auto_ontology_mcp` output's), and two schema rules checked on the same group's input: the JSON-LD output never
//! states a rule about a public term, and an OWL schema's unread rules are reported in
//! `meta.warnings` while the rules it can hold are kept. For Meta Ontology Lean's
//! closed-world check (MOL-96): `--current-only` leaves retired facts out, two runs write
//! facts in the same order, and the closed-world fixture fits MOL's kernel proof budget.
//! Offline, no API key.

use serde_json::Value;
use std::collections::BTreeSet;
use std::process::Command;

use ontology_engine::serializer::property_graph::{CONTRACT, CONTRACT_VERSION};

const DIR: &str = "tests/fixtures/property_graph";

#[path = "common/pg_shape.rs"]
mod pg_shape;
use pg_shape::shape_of;

fn extract(args: &[&str]) -> Value {
    serde_json::from_slice(&extract_raw(args)).expect("stdout is JSON")
}

/// The CLI's stdout, as written.
fn extract_raw(args: &[&str]) -> Vec<u8> {
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .arg("extract")
        .args(args)
        .args(["-m", "strict"])
        .args(if args.contains(&"--strategy") {
            &[][..]
        } else {
            &["--offline"][..]
        })
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn group_b(format: &str) -> Value {
    extract(&[
        &format!("{DIR}/team.csv"),
        "--schema",
        &format!("{DIR}/team.schema.yaml"),
        "-f",
        format,
    ])
}

fn example() -> Value {
    pinned("example.json")
}

fn pinned(file: &str) -> Value {
    let raw =
        std::fs::read_to_string(format!("{}/{DIR}/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    serde_json::from_str(&raw).unwrap()
}

/// `current_only.txt` read by `current_only_plugin.py`: order A-17's PLACED_BY (a
/// `many_to_one` relation) to Ann Park was corrected to Ben Cho, so that old edge is
/// `superseded`; order B-02 was withdrawn (`retracted`), with an edge to Carl Diaz.
fn current_only_run(extra: &[&str]) -> Vec<u8> {
    let mut args = vec![
        format!("{DIR}/current_only.txt"),
        "--schema".into(),
        format!("{DIR}/current_only.schema.yaml"),
        "--strategy".into(),
        format!("{DIR}/current_only_plugin.py"),
    ];
    args.extend(extra.iter().map(|a| a.to_string()));
    extract_raw(&args.iter().map(String::as_str).collect::<Vec<_>>())
}

/// `held.txt` read by `held_plugin.py`, a stand-in for a model that bends facts to the
/// schema, with `TAKES` ends swapped in `held.schema.yaml` and the direction check on.
fn held_run() -> Value {
    extract(&[
        &format!("{DIR}/held.txt"),
        "--schema",
        &format!("{DIR}/held.schema.yaml"),
        "--strategy",
        &format!("{DIR}/held_plugin.py"),
        "--check-direction",
    ])
}

#[test]
fn the_example_states_its_contract() {
    let ex = example();
    assert_eq!(ex["meta"]["contract"], CONTRACT);
    assert_eq!(ex["meta"]["contract_version"], CONTRACT_VERSION);
    assert_eq!(CONTRACT, "ontology-anything-property-graph");
    assert_eq!(CONTRACT_VERSION, "1.5");
    for key in ["meta", "schema", "entities", "relations"] {
        assert!(ex.get(key).is_some(), "example has no {key}");
    }
}

#[test]
fn property_graph_output_keeps_the_example_shape() {
    let out = group_b("property_graph");
    let (now, pinned) = (shape_of(&out), shape_of(&example()));
    let added: Vec<_> = now.difference(&pinned).collect();
    let removed: Vec<_> = pinned.difference(&now).collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "property_graph shape changed; update tests/fixtures/property_graph/example.json \
         (and CONTRACT_VERSION when a key is renamed or removed).\nadded: {added:#?}\nremoved: {removed:#?}"
    );
    assert_eq!(
        out["schema"],
        example()["schema"],
        "schema differs from the example"
    );
    assert_eq!(out["meta"]["contract"], CONTRACT);
    assert_eq!(out["meta"]["contract_version"], CONTRACT_VERSION);
    // Other formats keep their own meta: the property graph contract is not stamped there.
    assert!(group_b("json_ld")["meta"].get("contract").is_none());
}

#[test]
fn every_iri_says_whether_the_user_declared_it_or_the_table_guessed_it() {
    let out = group_b("property_graph");
    let src = |kind: &str, name: &str| -> (Option<String>, Option<String>) {
        let t = out["schema"][kind]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("no {name}"));
        (
            t["iri"].as_str().map(str::to_string),
            t["iri_source"].as_str().map(str::to_string),
        )
    };
    let s = |a: &str, b: &str| (Some(a.to_string()), Some(b.to_string()));
    assert_eq!(
        src("entity_types", "Employee"),
        s("https://schema.org/Person", "user")
    );
    assert_eq!(
        src("entity_types", "Team"),
        s("https://schema.org/Organization", "user")
    );
    assert_eq!(
        src("entity_types", "Product"),
        s("https://schema.org/Product", "builtin")
    );
    assert_eq!(src("entity_types", "Staff"), (None, None));
    assert_eq!(
        src("relation_types", "MEMBER_OF"),
        s("https://schema.org/memberOf", "builtin")
    );
    assert_eq!(src("relation_types", "MANAGES"), (None, None));
    // The schema that rides along in JSON-LD says the same.
    let ld = group_b("json_ld");
    let emp = ld["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Product")
        .unwrap();
    assert_eq!(emp["iri_source"], "builtin");
}

#[test]
fn json_ld_states_no_rule_about_a_public_term() {
    let ld = group_b("json_ld");
    let graph = ld["@graph"].as_array().unwrap();
    let rules = [
        "rdfs:subClassOf",
        "rdfs:domain",
        "rdfs:range",
        "rdfs:subPropertyOf",
    ];
    for n in graph {
        let id = n["@id"].as_str().unwrap_or_default();
        if id.starts_with("https://schema.org/") || id.starts_with("http://xmlns.com/") {
            for r in rules {
                assert!(n.get(r).is_none(), "{id} gets {r}: {n}");
            }
        }
    }
    let node = |id: &str| {
        graph
            .iter()
            .find(|n| n["@id"] == id)
            .unwrap_or_else(|| panic!("no {id}"))
    };
    let emp = node("urn:ontology-anything:vocab:Employee");
    assert_eq!(
        emp["rdfs:subClassOf"]["@id"],
        "urn:ontology-anything:vocab:Staff"
    );
    let eq: Vec<&str> = emp["owl:equivalentClass"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["@id"].as_str())
        .collect();
    assert_eq!(
        eq,
        [
            "https://schema.org/Person",
            "http://xmlns.com/foaf/0.1/Person"
        ]
    );
    let member = node("urn:ontology-anything:vocab:member_of");
    assert_eq!(
        member["rdfs:domain"]["@id"],
        "urn:ontology-anything:vocab:Employee"
    );
    assert_eq!(
        member["rdfs:range"]["@id"],
        "urn:ontology-anything:vocab:Team"
    );
    assert_eq!(
        member["owl:equivalentProperty"][0]["@id"],
        "https://schema.org/memberOf"
    );
    // Facts still read the public term.
    assert_eq!(ld["@context"]["Employee"], "https://schema.org/Person");
}

#[test]
fn owl_rules_the_schema_cannot_hold_are_reported() {
    let out = extract(&[
        &format!("{DIR}/team.csv"),
        "--schema",
        &format!("{DIR}/owl-schema.ttl"),
    ]);
    let warnings: Vec<&str> = out["meta"]["warnings"]
        .as_array()
        .expect("meta.warnings")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let find = |kind: &str| {
        warnings
            .iter()
            .find(|w| w.contains(kind))
            .unwrap_or_else(|| panic!("no warning for {kind}: {warnings:#?}"))
            .to_string()
    };
    assert!(find("owl:inverseOf").contains("manages inverseOf"));
    let restriction = find("owl:Restriction");
    assert!(
        restriction.contains("Manager (manages someValuesFrom Product)"),
        "{restriction}"
    );
    // The two OWL rules, and the two columns the schema has no property for.
    assert_eq!(warnings.len(), 4, "{warnings:#?}");
    for col in ["title", "language"] {
        let w = format!("column \"{col}\" matches nothing in the schema");
        assert!(warnings.contains(&w.as_str()), "{warnings:#?}");
    }
    // `owl:disjointWith` and `owl:equivalentClass` to a named class are kept, not reported.
    let et = |name: &str| {
        out["schema"]["entity_types"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("no entity type {name}"))
            .clone()
    };
    assert_eq!(et("Employee")["disjoint_with"], serde_json::json!(["Team"]));
    assert_eq!(
        et("Product")["disjoint_with"],
        serde_json::json!(["Employee"])
    );
    assert_eq!(
        et("Employee")["same_as"],
        serde_json::json!(["https://schema.org/Person"])
    );
}

/// Each `schema.entity_types[]` of the property graph against the `define_entity` the
/// `auto_ontology_mcp` output makes for the same input: same table, and every property
/// maps to a column that entity defines.
fn assert_store_names_agree(input: &str, schema: &str) -> Value {
    let pg = extract(&[input, "--schema", schema, "-f", "property_graph"]);
    let aom = extract(&[input, "--schema", schema, "-f", "auto_ontology_mcp"]);
    let types = pg["schema"]["entity_types"].as_array().unwrap();
    assert!(!types.is_empty());
    for t in types {
        let name = t["name"].as_str().unwrap();
        let def = aom["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .unwrap_or_else(|| panic!("{input}: no define_entity for {name}"));
        let store = &t["auto_ontology_mcp"];
        assert_eq!(store["table"], def["table"], "{input}: table of {name}");
        let defined: BTreeSet<&str> = def["columns"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["name"].as_str())
            .collect();
        let columns = store["columns"].as_object().unwrap();
        for prop in t["properties"].as_object().unwrap().keys() {
            let col = columns[prop]
                .as_str()
                .unwrap_or_else(|| panic!("{name}.{prop}"));
            assert!(
                defined.contains(col),
                "{input}: {name}.{prop} -> {col} is not a column"
            );
        }
        for k in def["keys"].as_array().unwrap() {
            assert!(
                columns.values().any(|c| c == k),
                "{input}: key column {k} of {name} has no property"
            );
        }
    }
    pg
}

#[test]
fn store_names_match_the_auto_ontology_mcp_output() {
    // Korean names have no ASCII left, so auto-ontology-mcp hashes them; a reader
    // cannot guess these and must take them from the output.
    let pg = assert_store_names_agree(
        &format!("{DIR}/names-a.csv"),
        &format!("{DIR}/names-a.schema.yaml"),
    );
    let staff = pg["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "직원")
        .unwrap();
    assert_eq!(staff["auto_ontology_mcp"]["table"], "entity_9fb47775s");
    assert_eq!(
        staff["auto_ontology_mcp"]["columns"]["직함"],
        "col_f4d600b7"
    );
    assert_eq!(staff["auto_ontology_mcp"]["columns"]["name"], "name");
    let company = pg["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Company")
        .unwrap();
    assert_eq!(company["auto_ontology_mcp"]["table"], "companies");

    // A key property named `id` is the column `external_id` in the store.
    let dir = tempfile::tempdir().unwrap();
    let (csv, yaml) = (dir.path().join("ids.csv"), dir.path().join("ids.yaml"));
    std::fs::write(&csv, "id,name\nP-1,Alex Chen\nP-2,Priya Natarajan\n").unwrap();
    std::fs::write(
        &yaml,
        "entity_types:\n  - {name: Person, properties: {id: {type: string, required: true}, name: {type: string}}, keys: [id]}\n",
    )
    .unwrap();
    let pg = assert_store_names_agree(csv.to_str().unwrap(), yaml.to_str().unwrap());
    let person = &pg["schema"]["entity_types"][0]["auto_ontology_mcp"];
    assert_eq!(person["table"], "persons");
    assert_eq!(person["columns"]["id"], "external_id");

    assert_store_names_agree(
        &format!("{DIR}/team.csv"),
        &format!("{DIR}/team.schema.yaml"),
    );
}

#[test]
fn the_example_pins_the_store_names_shape() {
    let ex = example();
    let types = ex["schema"]["entity_types"].as_array().unwrap();
    assert!(!types.is_empty());
    for t in types {
        let store = t["auto_ontology_mcp"]
            .as_object()
            .unwrap_or_else(|| panic!("{} has no auto_ontology_mcp", t["name"]));
        assert_eq!(
            store.keys().map(String::as_str).collect::<Vec<_>>(),
            ["columns", "table"]
        );
        assert!(store["table"].is_string());
        let columns = store["columns"].as_object().unwrap();
        assert!(columns.values().all(Value::is_string));
        // Every property has a column, and nothing else does.
        assert_eq!(
            columns.keys().collect::<Vec<_>>(),
            t["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>()
        );
    }
    let emp = types.iter().find(|t| t["name"] == "Employee").unwrap();
    assert_eq!(emp["auto_ontology_mcp"]["table"], "employees");
    assert_eq!(emp["auto_ontology_mcp"]["columns"]["title"], "title");
    // The 1.0 keys are still there.
    for key in ["name", "properties", "keys", "synonyms", "description"] {
        assert!(emp.get(key).is_some(), "Employee lost {key}");
    }
}

#[test]
fn held_relations_carry_both_ends_typed() {
    let out = held_run();
    let (now, pinned_shape) = (shape_of(&out), shape_of(&pinned("held-example.json")));
    let added: Vec<_> = now.difference(&pinned_shape).collect();
    let removed: Vec<_> = pinned_shape.difference(&now).collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "held shape changed; update tests/fixtures/property_graph/held-example.json.\nadded: {added:#?}\nremoved: {removed:#?}"
    );
    assert_eq!(out["meta"]["contract_version"], CONTRACT_VERSION);
    let ids: BTreeSet<&str> = out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    let held = out["held"].as_array().expect("held");
    let rels: Vec<&Value> = held.iter().filter(|h| h["kind"] == "relation").collect();
    assert_eq!(rels.len(), 2, "{held:#?}");
    for h in &rels {
        for key in ["source_type", "target_type", "source_name", "target_name"] {
            assert!(h[key].is_string(), "{key} missing on {h}");
        }
        for key in ["source_id", "target_id"] {
            let id = h[key]
                .as_str()
                .unwrap_or_else(|| panic!("{key} missing on {h}"));
            assert!(ids.contains(id), "{key} {id} is not in entities");
        }
        assert_eq!(
            h["name"],
            format!(
                "{} -> {}",
                h["source_name"].as_str().unwrap(),
                h["target_name"].as_str().unwrap()
            ),
            "the old `name` key is kept"
        );
    }
    let prescribed = rels.iter().find(|h| h["type"] == "PRESCRIBED").unwrap();
    assert_eq!(prescribed["source_type"], "Patient");
    assert_eq!(prescribed["target_type"], "Medication");
}

/// Meta Ontology Lean (acb0c7d3) keeps `contracts/ontology-anything/different_from.example.json`,
/// written by this engine at e645e097 from `people.csv` (`name\nAlex Chen\nChen\n`) and
/// `people.ttl`, as the input its `different_from` -> `diffInd` reader is tested on.
/// `different_from.json` is that file byte for byte; the same command has to write it again.
#[test]
fn different_from_contract_copy_matches_meta_ontology_lean() {
    let dir = tempfile::tempdir().unwrap();
    // Written here, not checked in: a CRLF checkout would change `source_blake3` and offsets.
    let csv = dir.path().join("people.csv");
    std::fs::write(&csv, "name\nAlex Chen\nChen\n").unwrap();
    let ttl = format!("{}/{DIR}/people.ttl", env!("CARGO_MANIFEST_DIR"));
    let mut out = extract(&[
        csv.to_str().unwrap(),
        "--schema",
        &ttl,
        "-f",
        "property_graph",
    ]);
    let mut pinned = pinned("different_from.json");
    // Values that change from run to run, and the contract version, which later minor
    // versions raise without changing this document's keys (the copy stays MOL's file).
    for doc in [&mut out, &mut pinned] {
        doc["meta"]["elapsed_ms"] = Value::from(0);
        doc["meta"]["cache_hit"] = Value::from(false);
        doc["meta"]["contract_version"] = Value::from(CONTRACT_VERSION);
    }
    // 1.5 adds `by` to each entity; the table typed both, so it says `source`.
    for e in out["entities"].as_array_mut().unwrap() {
        let by = e.as_object_mut().unwrap().remove("by");
        assert_eq!(by, Some(Value::from("source")), "{e}");
    }
    assert_eq!(
        out, pinned,
        "property_graph output drifted from Meta Ontology Lean's different_from contract copy"
    );
    let c = &out["schema"]["constraints"][0];
    assert_eq!(c["kind"], "different_from");
    assert_eq!(
        c["params"]["members"],
        serde_json::json!(["Alex Chen", "Chen"])
    );
}

/// Meta Ontology Lean (MOL-93 222794e, unchanged at MOL-96 918be7a) checks SHACL shapes and `property_graph`
/// constraints in closed world. `closed_world/` holds its fixtures: `--schema` reads the
/// shapes with no warning and keeps every rule as the schema states it, and the staff
/// `property_graph.json` (and its violating variant) is a `property_graph` document: every
/// key path is one the example has, and its `required` email is the rule both sides check.
#[test]
fn mol_closed_world_fixtures() {
    use ontology_engine::ir::{Entity, Relation};
    use ontology_engine::pipeline::validator::validate_graph;
    use ontology_engine::schema::load::schema_from_text;
    use ontology_engine::schema::{OntologySchema, SchemaMode};

    let cw = format!("{DIR}/closed_world");
    let raw =
        std::fs::read_to_string(format!("{}/{cw}/shapes.ttl", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let (schema, warnings, _) = schema_from_text(&raw, "ttl").unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let prop = |ty: &str, p: &str| {
        schema
            .entity_types
            .iter()
            .find(|t| t.name == ty)
            .and_then(|t| t.properties.get(p))
            .unwrap_or_else(|| panic!("{ty}.{p} in {schema:#?}"))
            .clone()
    };
    // sh:minCount 1 + sh:datatype xsd:string
    let email = prop("Customer", "email");
    assert!(email.required && email.prop_type == "string", "{email:?}");
    // sh:in
    assert_eq!(
        prop("Order", "status").enum_values,
        Some(vec!["open".into(), "paid".into(), "cancelled".into()])
    );
    // sh:datatype xsd:decimal
    assert_eq!(prop("Order", "total").prop_type, "number");
    // sh:class + sh:maxCount 1 -> a many_to_one relation; sh:minCount 1 -> relation_count
    let rel = schema
        .relation_types
        .iter()
        .find(|r| r.source == "Order" && r.target == "Customer")
        .expect("Order -> Customer relation");
    assert_eq!(rel.cardinality.as_deref(), Some("many_to_one"));
    assert!(
        schema.constraints.iter().any(|c| c.kind == "relation_count"
            && c.target == "Order"
            && c.params["min"] == 1
            && c.params["relation"] == rel.name.as_str()),
        "{:?}",
        schema.constraints
    );
    // The same through the CLI: no schema warning in meta, only the team table's
    // columns, which this order schema has no property for.
    let out = extract(&[
        &format!("{cw}/../team.csv"),
        "--schema",
        &format!("{cw}/shapes.ttl"),
    ]);
    let ws = out["meta"]["warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        ws.iter().all(|w| w
            .as_str()
            .is_some_and(|w| w.starts_with("column \"") && w.contains("matches nothing"))),
        "{ws:?}"
    );

    let example = shape_of(&example());
    for (file, broken) in [
        ("property_graph.json", false),
        ("violating/property_graph.json", true),
    ] {
        let doc = pinned(&format!("closed_world/{file}"));
        let extra: Vec<String> = shape_of(&doc).difference(&example).cloned().collect();
        assert!(
            extra.is_empty(),
            "{file}: key paths the contract does not have: {extra:?}"
        );
        let schema: OntologySchema = serde_json::from_value(doc["schema"].clone())
            .unwrap_or_else(|e| panic!("{file}: schema: {e}"));
        schema.validate().unwrap_or_else(|e| panic!("{file}: {e}"));
        let ents: Vec<Entity> = serde_json::from_value(doc["entities"].clone()).unwrap();
        let rels: Vec<Relation> = serde_json::from_value(doc["relations"].clone()).unwrap();
        assert_eq!(ents.len(), 2, "{file}");
        let missing: Vec<String> = validate_graph(&schema, SchemaMode::Strict, &ents, &rels)
            .into_iter()
            .filter(|v| v.code == "MISSING_REQUIRED_PROPERTY")
            .map(|v| v.item_id)
            .collect();
        let want: Vec<String> = if broken { vec!["e2".into()] } else { vec![] };
        assert_eq!(
            missing, want,
            "{file}: Ben Cho has no email in the violating copy"
        );
    }
}

fn ids(v: &Value, list: &str) -> Vec<String> {
    v[list]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect()
}

fn edges(v: &Value) -> Vec<(String, String, Option<String>)> {
    v["relations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["source_id"].as_str().unwrap().to_string(),
                r["target_id"].as_str().unwrap().to_string(),
                r["status"].as_str().map(str::to_string),
            )
        })
        .collect()
}

/// `--current-only` leaves out the corrected PLACED_BY edge of a `many_to_one` relation,
/// the retracted order and its edge, keeps every current fact as it was, and states the
/// counts in `meta.warnings`. The output keeps the contract's keys and version.
#[test]
fn current_only_leaves_out_corrected_edges_and_retracted_entities() {
    let all: Value = serde_json::from_slice(&current_only_run(&[])).unwrap();
    let cur: Value = serde_json::from_slice(&current_only_run(&["--current-only"])).unwrap();
    let s = |x: &str| x.to_string();

    // By default the history stays, as contract 1.3 writes it.
    assert_eq!(ids(&all, "entities"), ["a17", "ann", "ben", "b02", "carl"]);
    assert_eq!(all["entities"][3]["status"], "retracted");
    assert_eq!(
        edges(&all),
        [
            (s("a17"), s("ann"), Some(s("superseded"))),
            (s("a17"), s("ben"), None),
            (s("b02"), s("carl"), None),
        ]
    );
    // The fixture plugin stands for a model, so its entities are `ai:` and the run says
    // so once (MOL-132); no other warning without the flag.
    let ai_warning = all["meta"]["warnings"][0]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(ai_warning.contains("MOL-132"), "{}", all["meta"]);
    assert_eq!(all["meta"]["warnings"], serde_json::json!([ai_warning]));
    assert_eq!(
        all["meta"]["entity_typed_by"],
        serde_json::json!({"ai": 5, "source": 0})
    );

    // Only what holds now: one customer for A-17, no B-02.
    assert_eq!(ids(&cur, "entities"), ["a17", "ann", "ben", "carl"]);
    assert_eq!(edges(&cur), [(s("a17"), s("ben"), None)]);
    for list in ["entities", "relations"] {
        for f in cur[list].as_array().unwrap() {
            assert!(f.get("status").is_none() && f.get("retracted_reason").is_none());
        }
    }
    // Each kept fact is written exactly as without the flag.
    for list in ["entities", "relations"] {
        for f in cur[list].as_array().unwrap() {
            let same = all[list]
                .as_array()
                .unwrap()
                .iter()
                .find(|g| g["id"] == f["id"]);
            assert_eq!(Some(f), same, "{list} {} changed", f["id"]);
        }
    }
    assert_eq!(
        cur["meta"]["warnings"],
        serde_json::json!([
            "current_only: left out 1 superseded or retracted entity, 1 superseded or retracted relation and 1 relation with an end left out",
            ai_warning
        ])
    );
    assert_eq!(cur["meta"]["contract_version"], CONTRACT_VERSION);
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&cur), keys(&all));
    // `meta.warnings` is the run's existing list, which the line joins.
    let added: Vec<String> = shape_of(&cur)
        .difference(&shape_of(&all))
        .cloned()
        .collect();
    assert!(
        added.is_empty(),
        "--current-only added a key path: {added:?}"
    );
}

/// `--current-only` asked of another format is ignored, and says so.
#[test]
fn current_only_is_ignored_outside_property_graph() {
    let out: Value =
        serde_json::from_slice(&current_only_run(&["--current-only", "-f", "json_ld"])).unwrap();
    let text = out.to_string();
    assert!(text.contains("B-02"), "jsonld keeps the retracted order");
    assert!(
        text.contains("current_only applies to property_graph only"),
        "{text}"
    );
}

/// Spans of the top-level values of a compact JSON object, by key.
fn top_level(doc: &[u8]) -> std::collections::BTreeMap<String, &[u8]> {
    let mut out = std::collections::BTreeMap::new();
    let (mut depth, mut in_str, mut esc) = (0usize, false, false);
    let (mut key_start, mut key, mut val_start) = (0usize, String::new(), 0usize);
    for (i, &b) in doc.iter().enumerate() {
        if in_str {
            match (esc, b) {
                (true, _) => esc = false,
                (false, b'\\') => esc = true,
                (false, b'"') => {
                    in_str = false;
                    if depth == 1 && val_start == 0 {
                        key = String::from_utf8_lossy(&doc[key_start + 1..i]).into_owned();
                    }
                }
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => {
                in_str = true;
                key_start = i;
            }
            b':' if depth == 1 => val_start = i + 1,
            b'{' | b'[' => depth += 1,
            // The end of a top-level value: the next key's comma or the closing brace.
            b',' | b'}' if depth == 1 => {
                if val_start > 0 {
                    out.insert(std::mem::take(&mut key), &doc[val_start..i]);
                    val_start = 0;
                }
                if b == b'}' {
                    depth -= 1;
                }
            }
            b'}' | b']' => depth -= 1,
            _ => {}
        }
    }
    out
}

/// Meta Ontology Lean (MOL-96) names a closed-world break by the position of its fact in
/// the graph it reads from `entities` and `relations`, so the same input must write
/// those arrays in the same order, byte for byte, on every run.
#[test]
fn stable_order_same_input_writes_the_same_entities_and_relations() {
    type Run = Box<dyn Fn() -> Vec<u8>>;
    let runs: [(&str, Run); 4] = [
        (
            "team.csv",
            Box::new(|| {
                extract_raw(&[
                    &format!("{DIR}/team.csv"),
                    "--schema",
                    &format!("{DIR}/team.schema.yaml"),
                ])
            }),
        ),
        ("current_only", Box::new(|| current_only_run(&[]))),
        (
            "current_only --current-only",
            Box::new(|| current_only_run(&["--current-only"])),
        ),
        (
            "held.txt",
            Box::new(|| {
                extract_raw(&[
                    &format!("{DIR}/held.txt"),
                    "--schema",
                    &format!("{DIR}/held.schema.yaml"),
                    "--strategy",
                    &format!("{DIR}/held_plugin.py"),
                    "--check-direction",
                ])
            }),
        ),
    ];
    for (name, run) in &runs {
        let (a, b) = (run(), run());
        let (ta, tb) = (top_level(&a), top_level(&b));
        for key in ["entities", "relations", "held"] {
            assert_eq!(
                ta.get(key),
                tb.get(key),
                "{name}: {key} differ between two runs"
            );
        }
        assert!(
            ta.get("entities").is_some_and(|e| e.len() > 2),
            "{name}: no entities read"
        );
        // The scanner found the arrays the JSON reader finds.
        let v: Value = serde_json::from_slice(&a).unwrap();
        let ents: Value = serde_json::from_slice(ta["entities"]).unwrap();
        assert_eq!(ents, v["entities"], "{name}");
        let rels: Value = serde_json::from_slice(ta["relations"]).unwrap();
        assert_eq!(rels, v["relations"], "{name}");
    }
}

/// Meta Ontology Lean (MOL-161, `kernel_isolation_multiline_filename`) keeps a closed-world
/// header comment on one line whatever the `property_graph.json` file name holds, and
/// reuses its whole baseline when a re-extracted graph is unchanged. A merged folder whose
/// subpath holds a newline, `/-` and `-/` must write the same `property_graph` bytes on
/// every run (all but `meta.elapsed_ms`), and every Turtle `#` and Mermaid `%%` comment that
/// names that path or a schema rule must stay one line.
#[cfg(unix)]
#[test]
fn multiline_subpath_keeps_property_graph_bytes_and_one_line_comments() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("in/line one\nINJECTED/-draft-/x -/ y");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::copy(
        format!("{}/{DIR}/team.csv", env!("CARGO_MANIFEST_DIR")),
        sub.join("team\r\nINJECTED.csv"),
    )
    .unwrap();
    let mut schema = std::fs::read_to_string(format!(
        "{}/{DIR}/team.schema.yaml",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    // A pattern XPath regex does not read, so the Turtle output writes its `#` comment.
    schema.push_str(
        "  - { kind: pattern, target: Team.name, params: { pattern: \"^\\\\p{Lu}.*$\" } }\n",
    );
    let schema_path = dir.path().join("team.schema.yaml");
    std::fs::write(&schema_path, schema).unwrap();
    let input = dir.path().join("in");
    let run = |format: &str| {
        extract_raw(&[
            input.to_str().unwrap(),
            "--merge",
            "--schema",
            schema_path.to_str().unwrap(),
            "-f",
            format,
        ])
    };

    let (a, b) = (run("property_graph"), run("property_graph"));
    let (ta, tb) = (top_level(&a), top_level(&b));
    for key in ["entities", "relations", "schema", "held"] {
        assert_eq!(ta.get(key), tb.get(key), "{key} differ between two runs");
    }
    let keys: Vec<&String> = ta.keys().collect();
    assert_eq!(keys, tb.keys().collect::<Vec<_>>(), "top-level key order");
    let without_elapsed = |raw: &[u8]| {
        let mut v: Value = serde_json::from_slice(raw).unwrap();
        v["meta"].as_object_mut().unwrap().remove("elapsed_ms");
        v
    };
    assert_eq!(without_elapsed(&a), without_elapsed(&b));
    let graph: Value = serde_json::from_slice(&a).unwrap();
    assert!(arr(&graph, "entities").len() > 2, "no entities read");
    assert!(
        graph["entities"]
            .to_string()
            .contains("line one\\nINJECTED/-draft-/x -/ y"),
        "the facts name the file by its subpath: {}",
        graph["entities"]
    );

    for (format, mark) in [("turtle", "#"), ("mermaid", "%%")] {
        let text = String::from_utf8(run(format)).unwrap();
        // A broken comment would start a line with the text after the newline.
        for line in text.lines() {
            assert!(
                !line.trim_start().starts_with("INJECTED") && !line.trim_start().starts_with("/-"),
                "{format}: a comment broke onto its own line: {line:?}"
            );
        }
        let comments: Vec<&str> = text.lines().filter(|l| l.starts_with(mark)).collect();
        assert!(comments.len() > 1, "{format}: {text}");
        if format == "mermaid" {
            assert!(
                comments
                    .iter()
                    .any(|c| c.contains("line one INJECTED/-draft-/x -/ y/team  INJECTED.csv")),
                "{comments:#?}"
            );
        } else {
            assert!(
                comments
                    .iter()
                    .any(|c| c.starts_with("# sh:pattern on Team.name uses ")),
                "{comments:#?}"
            );
        }
    }
}

/// A `property_graph` document as Meta Ontology Lean's closed-world reader takes it
/// (`oaClosedWorld` in `MetaOntology/Read/Shacl.lean` at 918be7a): its facts, its
/// shapes and the breaks they find. Written from that reader's behaviour, not its code.
struct ClosedWorld {
    facts: Vec<(String, String, String)>,
    /// (class, path, min, max)
    shapes: Vec<(String, String, Option<u64>, Option<u64>)>,
}

/// Trimmed text of a JSON string, when it has any.
fn text(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn arr(v: &Value, k: &str) -> Vec<Value> {
    v[k].as_array().cloned().unwrap_or_default()
}

/// A cardinality's one name (`n:1` is `many_to_one`).
fn norm_card(c: &str) -> String {
    match c.trim().to_lowercase().as_str() {
        "one_to_one" | "one-to-one" | "1:1" => "one_to_one",
        "many_to_one" | "many-to-one" | "n:1" | "m:1" => "many_to_one",
        "one_to_many" | "one-to-many" | "1:n" | "1:m" => "one_to_many",
        "many_to_many" | "many-to-many" | "n:m" | "m:n" => "many_to_many",
        "functional" | "single" | "single_valued" => "functional",
        other => return other.to_string(),
    }
    .to_string()
}

/// At most one target per source.
fn single_valued(c: &str) -> bool {
    matches!(
        norm_card(c).as_str(),
        "one_to_one" | "many_to_one" | "functional"
    )
}

/// Lean's kernel proof budget (`CwSource.kernelOk`): a larger source stays at the
/// execution check level.
const MOL_MAX_FACTS: usize = 300;
const MOL_MAX_WORK: usize = 2500;
const MOL_MAX_BREAKS: usize = 100;

impl ClosedWorld {
    fn read(doc: &Value) -> Option<Self> {
        let schema = &doc["schema"];
        let mut facts = Vec::new();
        let mut shapes = Vec::new();
        let mut types = BTreeSet::new();
        for t in arr(schema, "entity_types") {
            let Some(tn) = t["name"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            types.insert(tn.to_string());
            if let Some(p) = text(&t["subclass_of"]) {
                facts.push((
                    format!("type:{tn}"),
                    "subClassOf".into(),
                    format!("type:{p}"),
                ));
            }
            let props: Vec<(String, Value)> = match &t["properties"] {
                Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                _ => arr(&t, "attributes")
                    .into_iter()
                    .filter_map(|a| Some((a["name"].as_str()?.to_string(), a)))
                    .collect(),
            };
            for (pn, pv) in props {
                if pv["required"] == Value::Bool(true) {
                    shapes.push((tn.to_string(), pn, Some(1), None));
                }
            }
        }
        // Relation name -> source type, for each single-valued relation.
        let mut single = std::collections::BTreeMap::new();
        for r in arr(schema, "relation_types") {
            let (Some(rn), Some(src)) = (
                r["name"].as_str().filter(|s| !s.is_empty()),
                r["source"].as_str().filter(|s| !s.is_empty()),
            ) else {
                continue;
            };
            if r["functional"] == Value::Bool(true)
                || text(&r["cardinality"]).is_some_and(single_valued)
            {
                single.insert(rn.to_string(), src.to_string());
            }
        }
        for c in arr(schema, "constraints") {
            let target = c["target"].as_str().unwrap_or("").trim().to_string();
            let ps = &c["params"];
            match c["kind"].as_str().unwrap_or("") {
                "required" => {
                    let (tn, pn) = match target.split('.').collect::<Vec<_>>()[..] {
                        [t, p] => (
                            t.trim(),
                            text(&ps["property"]).or(Some(p.trim()).filter(|p| !p.is_empty())),
                        ),
                        _ => (target.as_str(), text(&ps["property"])),
                    };
                    if let (Some(pn), true) = (pn, types.contains(tn)) {
                        shapes.push((tn.to_string(), pn.to_string(), Some(1), None));
                    }
                }
                "cardinality" => {
                    // Only the four named cardinalities count here, not `functional`.
                    let card = norm_card(text(&ps["cardinality"]).unwrap_or(""));
                    if matches!(card.as_str(), "one_to_one" | "many_to_one") {
                        for r in arr(schema, "relation_types") {
                            if let (true, Some(src)) =
                                (r["name"] == target.as_str(), r["source"].as_str())
                            {
                                single.insert(target.clone(), src.to_string());
                            }
                        }
                    }
                }
                "relation_count" => {
                    let rn = ps["relation"].as_str().unwrap_or("");
                    let out = ps["direction"].as_str().unwrap_or("out") == "out";
                    let min = ps["min"].as_u64().filter(|n| *n > 0);
                    let max = ps["max"].as_u64();
                    if out
                        && ps["class"].is_null()
                        && types.contains(&target)
                        && !rn.is_empty()
                        && (min.is_some() || max.is_some())
                    {
                        shapes.push((target.clone(), rn.to_string(), min, max));
                    }
                }
                _ => {}
            }
        }
        for (rn, src) in single {
            shapes.push((src, rn, None, Some(1)));
        }
        if shapes.is_empty() {
            return None;
        }
        for e in arr(doc, "entities") {
            let Some(id) = e["id"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let node = format!("entity:{id}");
            let ty = e["type"].as_str().unwrap_or("");
            facts.push((node.clone(), "type".into(), format!("type:{ty}")));
            let props = if e["properties"].is_object() {
                &e["properties"]
            } else {
                &e["attributes"]
            };
            if let Value::Object(m) = props {
                let mut kvs: Vec<_> = m.iter().collect();
                kvs.sort_by(|a, b| a.0.cmp(b.0));
                for (pn, pv) in kvs {
                    let vs = match pv {
                        Value::Array(xs) => xs.clone(),
                        x => vec![x.clone()],
                    };
                    for v in vs {
                        let lit = match &v {
                            Value::Null => continue,
                            Value::String(s) => s.trim().to_string(),
                            other => other.to_string(),
                        };
                        if !lit.is_empty() {
                            facts.push((node.clone(), pn.clone(), format!("lit:{lit}")));
                        }
                    }
                }
            }
        }
        for r in arr(doc, "relations") {
            let end = |a: &str, b: &str| r[a].as_str().or(r[b].as_str()).unwrap_or("").to_string();
            let (s, t, rn) = (
                end("source_id", "source"),
                end("target_id", "target"),
                end("type", "relation"),
            );
            if !s.is_empty() && !t.is_empty() && !rn.is_empty() {
                facts.push((format!("entity:{s}"), rn, format!("entity:{t}")));
            }
        }
        Some(Self { facts, shapes })
    }

    /// Each failing count of each shape on each focus node: a class target takes the
    /// instances of its subclasses, and values are counted once each.
    fn breaks(&self) -> usize {
        let classes_of = |node: &str| {
            let mut acc: BTreeSet<&str> = self
                .facts
                .iter()
                .filter(|f| f.0 == node && f.1 == "type")
                .map(|f| f.2.as_str())
                .collect();
            loop {
                let up: Vec<&str> = self
                    .facts
                    .iter()
                    .filter(|f| f.1 == "subClassOf" && acc.contains(f.0.as_str()))
                    .map(|f| f.2.as_str())
                    .filter(|c| !acc.contains(c))
                    .collect();
                if up.is_empty() {
                    return acc;
                }
                acc.extend(up);
            }
        };
        let nodes: BTreeSet<&str> = self
            .facts
            .iter()
            .filter(|f| f.1 == "type")
            .map(|f| f.0.as_str())
            .collect();
        let mut n = 0;
        for (class, path, min, max) in &self.shapes {
            let class = format!("type:{class}");
            for node in nodes
                .iter()
                .filter(|v| classes_of(v).contains(class.as_str()))
            {
                let vals: BTreeSet<&str> = self
                    .facts
                    .iter()
                    .filter(|f| f.0 == *node && &f.1 == path)
                    .map(|f| f.2.as_str())
                    .collect();
                n += usize::from(min.is_some_and(|m| (vals.len() as u64) < m));
                n += usize::from(max.is_some_and(|m| vals.len() as u64 > m));
            }
        }
        n
    }

    fn kernel_ok(&self) -> bool {
        let n = self.facts.len();
        n <= MOL_MAX_FACTS
            && n * (self.shapes.len() + 1) <= MOL_MAX_WORK
            && self.breaks() <= MOL_MAX_BREAKS
    }
}

/// The closed-world fixture is one Meta Ontology Lean source within its kernel proof
/// budget (at most 300 facts, facts x (shapes + 1) at most 2500, at most 100 breaks), so
/// MOL-96 proves its whole break list rather than only running the check. The same
/// count shows `--current-only` clearing the `many_to_one` break a corrected edge makes
/// for a reader that ignores `status`.
#[test]
fn mol_kernel_budget_closed_world_fixture_is_within_the_proof_budget() {
    for (file, want_breaks) in [
        ("property_graph.json", 0),
        ("violating/property_graph.json", 1),
    ] {
        let doc = pinned(&format!("closed_world/{file}"));
        let cw = ClosedWorld::read(&doc).unwrap_or_else(|| panic!("{file}: no shapes"));
        // 2 employees x (type + name + email); `name` and `email` required.
        let want_facts = if want_breaks == 0 { 6 } else { 5 };
        assert_eq!(cw.facts.len(), want_facts, "{file}: {:?}", cw.facts);
        assert_eq!(cw.shapes.len(), 2, "{file}: {:?}", cw.shapes);
        assert_eq!(cw.breaks(), want_breaks, "{file}");
        assert!(
            cw.kernel_ok(),
            "{file}: {} facts x ({} shapes + 1) is past MOL's kernel budget",
            cw.facts.len(),
            cw.shapes.len()
        );
    }

    let all: Value = serde_json::from_slice(&current_only_run(&[])).unwrap();
    let cur: Value = serde_json::from_slice(&current_only_run(&["--current-only"])).unwrap();
    let (all, cur) = (
        ClosedWorld::read(&all).unwrap(),
        ClosedWorld::read(&cur).unwrap(),
    );
    assert_eq!(
        all.breaks(),
        1,
        "A-17 has two customers when status is ignored"
    );
    assert_eq!(
        cur.breaks(),
        0,
        "--current-only leaves one customer per order"
    );
    assert!(all.kernel_ok() && cur.kernel_ok());
    assert!(cur.facts.len() < all.facts.len());
}

/// The budget itself: one fact past either bound leaves the kernel.
#[test]
fn mol_kernel_budget_bounds_match_kernel_ok() {
    let cw = |facts: usize, shapes: usize| ClosedWorld {
        facts: (0..facts)
            .map(|i| (format!("entity:{i}"), "p".into(), "lit:x".into()))
            .collect(),
        shapes: (0..shapes)
            .map(|i| (format!("T{i}"), "p".into(), Some(1), None))
            .collect(),
    };
    assert!(cw(300, 7).kernel_ok()); // 300 x 8 = 2400
    assert!(!cw(301, 0).kernel_ok());
    assert!(cw(250, 9).kernel_ok()); // 250 x 10 = 2500
    assert!(!cw(251, 9).kernel_ok());
}

/// Meta Ontology Lean's `not_exported` block (MOL-121) reaches `meta.schema_not_exported`
/// as written, so MOL's `roundtrip` and auto-ontology-mcp see every stated loss. Like
/// `schema_derived_from`, the key appears only when the schema had the block, and the
/// contract version stays 1.5 either way.
#[test]
fn schema_not_exported_reaches_meta_only_when_the_schema_has_it() {
    let fixture = "tests/fixtures/meta_ontology/not_exported/concepts.json";
    let concepts: Value = serde_json::from_str(
        &std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(CONTRACT_VERSION, "1.5");

    let out = extract(&[
        "examples/team.csv",
        "--schema",
        fixture,
        "-f",
        "property_graph",
    ]);
    let meta = &out["meta"];
    assert_eq!(meta["contract"], CONTRACT);
    assert_eq!(meta["contract_version"], "1.5");
    assert_eq!(
        meta["schema_not_exported"], concepts["not_exported"],
        "{meta}"
    );
    assert_eq!(
        meta["schema_not_exported"]["not_carried"],
        serde_json::json!({"disj": 2, "maxCard": 2, "sub": 5})
    );

    // The same schema without the block: no key, same version.
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("concepts.json");
    let mut without = concepts.clone();
    without.as_object_mut().unwrap().remove("not_exported");
    std::fs::write(&plain, without.to_string()).unwrap();
    let out = extract(&[
        "examples/team.csv",
        "--schema",
        plain.to_str().unwrap(),
        "-f",
        "property_graph",
    ]);
    assert!(
        out["meta"].get("schema_not_exported").is_none(),
        "{}",
        out["meta"]
    );
    assert_eq!(out["meta"]["contract_version"], "1.5");
    assert!(!out["meta"]["warnings"].to_string().contains("not exported"));
}
