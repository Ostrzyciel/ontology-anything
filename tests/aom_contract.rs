//! The `auto_ontology_mcp` output is a contract with auto-ontology-mcp: every object
//! is the argument of one of its tools and must pass that tool's real JSON Schema
//! (copied into `tests/fixtures/aom/`, see its README), plus the rules its handlers
//! check beyond the schema (column names, keys, known columns). The same real-world
//! entity keeps its id and key across documents, and a schema exported from
//! auto-ontology-mcp works as `--schema`: a store that took our output gives back its
//! relation types, `subclass_of` and declared IRIs, and what the store cannot keep or
//! the reader does not read is listed in `meta.warnings`. Offline, no API key.

use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use ontology_engine::schema::OntologySchema;
use ontology_engine::serializer::auto_ontology_mcp::{CONTRACT, CONTRACT_VERSION};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/aom");

fn tool_schemas() -> Value {
    let raw = std::fs::read_to_string(format!("{FIXTURES}/tool_schemas.json")).unwrap();
    serde_json::from_str(&raw).unwrap()
}

/// A JSON Schema subset validator: `type`, `required`, `properties`, `items`, `enum`, `const`,
/// `additionalProperties`, `anyOf`, `$defs` / `$ref`. Returns every violation with its path.
fn validate(schema: &Value, v: &Value, path: &str, errs: &mut Vec<String>) {
    validate_with_root(schema, schema, v, path, errs);
}

fn validate_with_root(root: &Value, schema: &Value, v: &Value, path: &str, errs: &mut Vec<String>) {
    if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        if let Some(name) = r.strip_prefix("#/$defs/") {
            if let Some(target) = root.get("$defs").and_then(|d| d.get(name)) {
                validate_with_root(root, target, v, path, errs);
                return;
            }
        }
        errs.push(format!("{path}: unresolved $ref `{r}`"));
        return;
    }
    if let Some(any) = schema.get("anyOf").and_then(Value::as_array) {
        let ok = any.iter().any(|s| {
            let mut e = Vec::new();
            validate_with_root(root, s, v, path, &mut e);
            e.is_empty()
        });
        if !ok {
            errs.push(format!("{path}: matches no anyOf branch: {v}"));
        }
        return;
    }
    if let Some(t) = schema.get("type") {
        let types: Vec<&str> = match t {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        let fits = |ty: &str| match ty {
            "string" => v.is_string(),
            "integer" => v.is_i64() || v.is_u64(),
            "number" => v.is_number(),
            "boolean" => v.is_boolean(),
            "null" => v.is_null(),
            "array" => v.is_array(),
            "object" => v.is_object(),
            _ => true,
        };
        if !types.iter().any(|t| fits(t)) {
            errs.push(format!("{path}: expected {types:?}, got {v}"));
            return;
        }
    }
    if let Some(c) = schema.get("const") {
        if c != v {
            errs.push(format!("{path}: {v} is not {c}"));
        }
    }
    if let Some(e) = schema.get("enum").and_then(Value::as_array) {
        if !e.contains(v) {
            errs.push(format!("{path}: {v} not in {e:?}"));
        }
    }
    if let Value::Object(obj) = v {
        let props = schema.get("properties").and_then(Value::as_object);
        for r in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !obj.contains_key(r) {
                errs.push(format!("{path}: missing required `{r}`"));
            }
        }
        for (k, val) in obj {
            match props.and_then(|p| p.get(k)) {
                Some(s) => validate_with_root(root, s, val, &format!("{path}.{k}"), errs),
                None => match schema.get("additionalProperties") {
                    Some(Value::Bool(false)) => {
                        errs.push(format!("{path}: unexpected property `{k}`"))
                    }
                    Some(s @ Value::Object(_)) => {
                        validate_with_root(root, s, val, &format!("{path}.{k}"), errs)
                    }
                    _ => {}
                },
            }
        }
    }
    if let (Value::Array(items), Some(s)) = (v, schema.get("items")) {
        for (i, it) in items.iter().enumerate() {
            validate_with_root(root, s, it, &format!("{path}[{i}]"), errs);
        }
    }
}

fn assert_valid(tool: &str, args: &Value, schemas: &Value) {
    let mut errs = Vec::new();
    validate(&schemas[tool], args, tool, &mut errs);
    assert!(
        errs.is_empty(),
        "{tool} arguments break its schema:\n{}",
        errs.join("\n")
    );
}

#[test]
fn the_validator_catches_violations() {
    let s = tool_schemas();
    let mut errs = Vec::new();
    validate(
        &s["add_records"],
        &json!({"entity": "X", "rows": []}),
        "add_records",
        &mut errs,
    );
    assert!(errs
        .iter()
        .any(|e| e.contains("missing required `records`")));
    assert!(errs
        .iter()
        .any(|e| e.contains("unexpected property `rows`")));
    errs.clear();
    validate(
        &s["save_passages"],
        &json!({"passages": [{"text": "a", "kind": "excerpt"}]}),
        "save_passages",
        &mut errs,
    );
    assert!(!errs.is_empty(), "kind must be quote, summary or note");
}

fn cli(args: &[&str]) -> Vec<u8> {
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .env_remove("AUTO_ONTOLOGY_VAULT")
        .arg("extract")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn json_of(args: &[&str]) -> Value {
    serde_json::from_slice(&cli(args)).expect("stdout is JSON")
}

fn is_ident(s: &str, max: usize) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_ascii_lowercase())
        && s.len() <= max
        && cs.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Contract 1.5 (auto-ontology-mcp AOM-231): in one `add_records` batch the current
/// records come before every superseded or retracted version, and a version's
/// `_superseded_by` is `{"keys": {...}}` naming a current record of the batch.
fn check_versions(batch: &Value, ctx: &str) {
    let rows = batch["records"].as_array().unwrap();
    let retired = |r: &Value| {
        r.get("_status")
            .and_then(Value::as_str)
            .is_some_and(|s| matches!(s, "superseded" | "retracted"))
    };
    if let Some(first) = rows.iter().position(retired) {
        assert!(
            rows[first..].iter().all(retired),
            "{ctx}: a current record follows a retired version: {rows:?}"
        );
    }
    for r in rows.iter().filter(|r| r.get("_superseded_by").is_some()) {
        assert!(
            retired(r),
            "{ctx}: only a retired version names a successor"
        );
        let keys = r["_superseded_by"]["keys"]
            .as_object()
            .unwrap_or_else(|| panic!("{ctx}: _superseded_by is {{\"keys\": ...}}: {r}"));
        assert!(!keys.is_empty(), "{ctx}: {r}");
        assert!(
            rows.iter()
                .filter(|c| !retired(c))
                .any(|c| keys.iter().all(|(k, v)| &c[k] == v)),
            "{ctx}: _superseded_by {keys:?} names no current record of the batch"
        );
    }
}

/// Every object against its tool's schema, and the rules auto-ontology-mcp's handlers
/// enforce on top (knowledge.py: `_column_spec`, `define_entity`, `add_records`).
fn check_contract(out: &Value, ctx: &str) {
    let schemas = tool_schemas();
    assert_eq!(out["meta"]["contract"], CONTRACT, "{ctx}");
    assert_eq!(out["meta"]["contract_version"], CONTRACT_VERSION, "{ctx}");

    let mut columns_of: std::collections::HashMap<String, HashSet<String>> = Default::default();
    for e in out["entities"].as_array().unwrap() {
        assert_valid("define_entity", e, &schemas);
        let name = e["name"].as_str().unwrap().to_string();
        let table = e["table"].as_str().unwrap();
        assert!(is_ident(table, 63), "{ctx}: table {table}");
        let cols: HashSet<String> = e["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect();
        assert!(!cols.is_empty(), "{ctx}: {name} has no column");
        for c in &cols {
            assert!(
                is_ident(c, 63) && c != "id",
                "{ctx}: column {c} is reserved or not snake_case ASCII"
            );
        }
        for k in e["keys"].as_array().unwrap() {
            assert!(
                cols.contains(k.as_str().unwrap()),
                "{ctx}: key {k} is not a column of {name}"
            );
        }
        columns_of.insert(name, cols);
    }
    let meta_keys = [
        "_locator",
        "_evidence",
        "_note",
        "_source",
        "_valid_from",
        "_valid_until",
        "_recorded_at",
        "_superseded_at",
        "_status",
        "_authorized_by",
        "_authorized_at",
        "_superseded_by",
        "_retracted_reason",
    ];
    for r in out["records"].as_array().unwrap() {
        assert_valid("add_records", r, &schemas);
        // The batch source is the output's `source`.
        let mut with_source = r.clone();
        with_source["source"] = out["source"].clone();
        assert_valid("add_records", &with_source, &schemas);
        let entity = r["entity"].as_str().unwrap();
        let cols = columns_of.get(entity).unwrap_or_else(|| {
            panic!("{ctx}: records for {entity}, which no define_entity creates")
        });
        for row in r["records"].as_array().unwrap() {
            for k in row.as_object().unwrap().keys() {
                assert!(
                    cols.contains(k) || meta_keys.contains(&k.as_str()),
                    "{ctx}: {entity} record has unknown column {k}"
                );
            }
        }
        check_versions(r, ctx);
    }
    for c in out["concepts"].as_array().unwrap() {
        assert_valid("save_concept", c, &schemas);
        for r in c["relations"].as_array().unwrap() {
            let verb = r["relation"].as_str().unwrap();
            assert!(
                is_ident(verb, 41) && verb.len() >= 2,
                "{ctx}: relation verb {verb}"
            );
        }
    }
    assert_valid(
        "save_passages",
        &json!({"passages": out["passages"], "source": out["source"]}),
        &schemas,
    );
    assert_valid(
        "save_glossary",
        &json!({"entries": out["glossary"]}),
        &schemas,
    );

    // `ingest_ontology_anything` accepts the whole payload as a JSON string.
    let payload_str = serde_json::to_string(out).expect("serialize payload");
    assert_valid(
        "ingest_ontology_anything",
        &json!({"payload": payload_str}),
        &schemas,
    );

    // `auto-ontology-mcp` trilogy.parse_payload(payload, "ontology_anything") invariants:
    let top = out
        .as_object()
        .unwrap_or_else(|| panic!("{ctx}: top-level output must be a JSON object"));
    let is_nonempty_val = |v: &Value| match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    };
    let has_any_section = [
        "source", "entities", "records", "concepts", "passages", "glossary", "held",
    ]
    .iter()
    .any(|k| top.get(*k).is_some_and(is_nonempty_val));
    assert!(
        has_any_section,
        "{ctx}: trilogy.parse_payload requires at least one non-empty top-level section"
    );
    if let Some(src) = top.get("source").filter(|v| !v.is_null()) {
        let src_obj = src
            .as_object()
            .unwrap_or_else(|| panic!("{ctx}: source must be a JSON object when present"));
        if !src_obj.is_empty() {
            let has_title = src_obj
                .get("title")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let has_uri = src_obj
                .get("uri")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            assert!(
                has_title || has_uri,
                "{ctx}: non-empty source requires source.title or source.uri to be non-empty"
            );
        }
    }
    let passages = out["passages"].as_array().unwrap();
    if !passages.is_empty() {
        let src = top
            .get("source")
            .and_then(Value::as_object)
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| panic!("{ctx}: passages require a non-empty source object"));
        let has_title = src
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        let has_uri = src
            .get("uri")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        assert!(
            has_title || has_uri,
            "{ctx}: passages require source.title or source.uri to be non-empty"
        );
    }
    for (i, e) in out["entities"].as_array().unwrap().iter().enumerate() {
        let name = e.get("name").and_then(Value::as_str).unwrap_or("");
        assert!(
            !name.trim().is_empty(),
            "{ctx}: entities[{i}] must have a non-empty name"
        );
        if let Some(cols) = e.get("columns").filter(|v| !v.is_null()) {
            let cols = cols
                .as_array()
                .unwrap_or_else(|| panic!("{ctx}: entities[{i}].columns must be an array"));
            for (j, col) in cols.iter().enumerate() {
                assert!(
                    col.is_object(),
                    "{ctx}: entities[{i}].columns[{j}] must be an object"
                );
                let col_name = col.get("name").and_then(Value::as_str).unwrap_or("");
                assert!(
                    !col_name.trim().is_empty(),
                    "{ctx}: entities[{i}].columns[{j}] must have a non-empty name"
                );
            }
        }
        if let Some(keys) = e.get("keys").filter(|v| !v.is_null()) {
            assert!(
                keys.is_array(),
                "{ctx}: entities[{i}].keys must be an array"
            );
        }
        if let Some(syns) = e.get("synonyms").filter(|v| !v.is_null()) {
            assert!(
                syns.is_array(),
                "{ctx}: entities[{i}].synonyms must be an array"
            );
        }
        if let Some(ont) = e.get("ontology").filter(|v| !v.is_null()) {
            assert!(
                ont.is_object(),
                "{ctx}: entities[{i}].ontology must be an object"
            );
        }
    }
    for (i, c) in out["concepts"].as_array().unwrap().iter().enumerate() {
        let name = c.get("name").and_then(Value::as_str).unwrap_or("");
        assert!(
            !name.trim().is_empty(),
            "{ctx}: concepts[{i}] must have a non-empty name"
        );
        if let Some(rels) = c.get("relations").filter(|v| !v.is_null()) {
            let rels = rels
                .as_array()
                .unwrap_or_else(|| panic!("{ctx}: concepts[{i}].relations must be an array"));
            for (j, rel) in rels.iter().enumerate() {
                assert!(
                    rel.is_object(),
                    "{ctx}: concepts[{i}].relations[{j}] must be an object"
                );
                let rel_name = rel.get("relation").and_then(Value::as_str).unwrap_or("");
                let target = rel.get("target").and_then(Value::as_str).unwrap_or("");
                assert!(
                    !rel_name.trim().is_empty(),
                    "{ctx}: concepts[{i}].relations[{j}] must have a non-empty relation"
                );
                assert!(
                    !target.trim().is_empty(),
                    "{ctx}: concepts[{i}].relations[{j}] must have a non-empty target"
                );
            }
        }
        if let Some(syns) = c.get("synonyms").filter(|v| !v.is_null()) {
            assert!(
                syns.is_array(),
                "{ctx}: concepts[{i}].synonyms must be an array"
            );
        }
        if let Some(ont) = c.get("ontology").filter(|v| !v.is_null()) {
            assert!(
                ont.is_object(),
                "{ctx}: concepts[{i}].ontology must be an object"
            );
        }
    }
    for (i, p) in passages.iter().enumerate() {
        let text = p.get("text").and_then(Value::as_str).unwrap_or("");
        assert!(
            !text.trim().is_empty(),
            "{ctx}: passages[{i}] must have non-empty text"
        );
    }
    if let Some(recs) = out.get("records").and_then(Value::as_array) {
        for (i, r) in recs.iter().enumerate() {
            let entity = r.get("entity").and_then(Value::as_str).unwrap_or("");
            assert!(
                !entity.trim().is_empty(),
                "{ctx}: records[{i}] must have a non-empty entity"
            );
            let rows = r
                .get("records")
                .and_then(Value::as_array)
                .unwrap_or_else(|| panic!("{ctx}: records[{i}].records must be an array"));
            for (j, row) in rows.iter().enumerate() {
                assert!(
                    row.is_object(),
                    "{ctx}: records[{i}].records[{j}] must be an object"
                );
            }
        }
    }
    if let Some(glossary) = out.get("glossary").filter(|v| !v.is_null()) {
        let glossary = glossary
            .as_array()
            .unwrap_or_else(|| panic!("{ctx}: glossary must be an array"));
        for (i, g) in glossary.iter().enumerate() {
            assert!(g.is_object(), "{ctx}: glossary[{i}] must be an object");
            let gname = g.get("name").and_then(Value::as_str).unwrap_or("");
            let gdef = g.get("definition").and_then(Value::as_str).unwrap_or("");
            assert!(
                !gname.trim().is_empty(),
                "{ctx}: glossary[{i}] must have a non-empty name"
            );
            assert!(
                !gdef.trim().is_empty(),
                "{ctx}: glossary[{i}] must have a non-empty definition"
            );
        }
    }
    if let Some(held) = out.get("held").filter(|v| !v.is_null()) {
        assert!(held.is_array(), "{ctx}: held must be an array");
    }
}

#[test]
fn c7_record_versions_pass_the_tool_contract_with_their_own_citations() {
    let out = json_of(&[
        "tests/fixtures/record_time/contracts.csv",
        "--offline",
        "-m",
        "strict",
        "--schema",
        "tests/fixtures/record_time/schema.yaml",
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&out, "contracts.csv");
    assert_eq!(out["source"]["title"], "contracts.csv");
    assert_eq!(
        out["source"]["blake3"],
        "e9df0351a685595b9d19042e39d9c45636338fad46f849aebac2a03eab45e758"
    );
    assert_eq!(out["entities"][0]["name"], "Contract");
    assert_eq!(out["entities"][0]["keys"], json!(["name"]));
    let batches = out["records"].as_array().unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0]["entity"], "Contract");
    let rows = batches[0]["records"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for (row, (amount, recorded_at, locator, quote)) in rows.iter().zip([
        (
            100,
            "2026-01-05T00:00:00Z",
            "chars 49-108",
            "C7,100,2026-01-01,2026-01-05T00:00:00Z,2026-02-10T00:00:00Z",
        ),
        (
            120,
            "2026-02-10T00:00:00Z",
            "chars 109-147",
            "C7,120,2026-01-01,2026-02-10T00:00:00Z",
        ),
    ]) {
        assert_eq!(row["name"], "C7");
        assert_eq!(row["amount"], amount);
        assert_eq!(row["_valid_from"], "2026-01-01");
        assert_eq!(row["_recorded_at"], recorded_at);
        assert_eq!(row["_locator"], locator);
        assert_eq!(row["_evidence"], quote);
    }
    assert_eq!(rows[0]["_superseded_at"], "2026-02-10T00:00:00Z");
    assert!(rows[1].get("_superseded_at").is_none());
}

#[test]
fn auto_ontology_mcp_output_matches_the_tool_schemas() {
    let dir = tempfile::tempdir().unwrap();
    // A table with a schema (strict types), the same table in auto mode (observed
    // properties only), and free text through a plugin strategy.
    let team = json_of(&[
        "examples/team.csv",
        "--schema",
        "examples/team.schema.yaml",
        "--offline",
        "-f",
        "auto_ontology_mcp",
    ]);
    assert!(!team["records"].as_array().unwrap().is_empty());
    check_contract(&team, "team.csv");

    // A schema missing a property the table has: the column must still be defined.
    let partial = dir.path().join("partial.yaml");
    std::fs::write(
        &partial,
        "entity_types:\n  - {name: Person, properties: {name: {type: string}}, keys: [name]}\n  - {name: Project, properties: {name: {type: string}}}\n  - {name: Organization, properties: {name: {type: string}}}\nrelation_types:\n  - {name: LEADS, source: Person, target: Project}\n",
    )
    .unwrap();
    let hybrid = json_of(&[
        "examples/team.csv",
        "--schema",
        partial.to_str().unwrap(),
        "--offline",
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&hybrid, "team.csv, partial schema");

    let notes = dir.path().join("notes.txt");
    std::fs::write(
        &notes,
        "Alex Chen designs the Ontology Engine. The Core Platform Team owns the Ontology Engine.",
    )
    .unwrap();
    let plugin = json_of(&[
        notes.to_str().unwrap(),
        "--strategy",
        "examples/plugins/cooccurrence.py",
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&plugin, "cooccurrence plugin");

    // A table whose parent_id points at its own key: a relation from Category to Category.
    let tree = dir.path().join("categories.csv");
    std::fs::write(
        &tree,
        "category_id,name,parent_id\n1,Electronics,\n2,Phones,1\n3,Laptops,1\n4,Smartphones,2\n",
    )
    .unwrap();
    let tree = json_of(&[
        tree.to_str().unwrap(),
        "--offline",
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&tree, "categories.csv, self-referencing parent_id");
    let category = tree["concepts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Category")
        .expect("a Category concept");
    assert!(
        category["relations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["relation"] == "has_parent" && r["target"] == "Category"),
        "{category:#}"
    );
}

fn norm(s: &str) -> String {
    s.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Organization records and ids from one CSV document.
fn org_key_and_id(csv: &Path, org: &str) -> (String, String) {
    let base = [
        csv.to_str().unwrap(),
        "--schema",
        "examples/team.schema.yaml",
        "--offline",
    ];
    let mut args = base.to_vec();
    args.extend(["-f", "auto_ontology_mcp"]);
    let aom = json_of(&args);
    let rows: Vec<&Value> = aom["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["entity"] == "Organization")
        .flat_map(|r| r["records"].as_array().unwrap())
        .collect();
    let key = rows
        .iter()
        .filter_map(|r| r["name"].as_str())
        .find(|n| norm(n) == org)
        .unwrap_or_else(|| panic!("no {org} record in {rows:?}"))
        .to_string();

    // Graph formats carry the entity id.
    let mut args = base.to_vec();
    args.extend(["-f", "neo4j_csv"]);
    let neo = json_of(&args);
    let nodes = neo["files"]["nodes.csv"].as_str().unwrap();
    let header: Vec<&str> = nodes.lines().next().unwrap().split(',').collect();
    let name_col = header.iter().position(|h| *h == "name").unwrap();
    let id = nodes
        .lines()
        .skip(1)
        .map(|l| l.split(',').collect::<Vec<_>>())
        .find(|f| f[1] == "Organization" && norm(f[name_col]) == norm(&key))
        .map(|f| f[0].to_string())
        .unwrap();
    (key, id)
}

#[test]
fn the_same_entity_keeps_its_key_and_id_across_documents() {
    let dir = tempfile::tempdir().unwrap();
    let header = "person,role,project,language,organization\n";
    let docs = [
        // Acme first, then another organization.
        "Alex Chen,CTO,Ontology Engine,Rust,Acme Corp\nPriya Natarajan,Staff Engineer,Evidence Verifier,Rust,Core Platform Team\n",
        // Acme last, with extra spaces.
        "Mateo Alvarez,ML Infra Lead,OpenRouter Adapter,Rust,Core Platform Team\nNaru Sol,Designer,Review Console,TypeScript,Acme   Corp\n",
        // Acme in capitals, in a longer document.
        "Ana Lima,Engineer,Search,Go,Data Team\nBo Park,Engineer,Index,Go,Data Team\nCy Ng,Lead,Graph,Rust,ACME Corp\n",
    ];
    let paths: Vec<_> = docs
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let p = dir.path().join(format!("doc{i}.csv"));
            std::fs::write(&p, format!("{header}{d}")).unwrap();
            p
        })
        .collect();
    let got: Vec<(String, String)> = paths
        .iter()
        .map(|p| org_key_and_id(p, "acme corp"))
        .collect();
    // Whitespace never changes the key; the id ignores case as well.
    assert_eq!(got[0], got[1], "same key and id with other spacing");
    assert_eq!(got[0].1, got[2].1, "same id in capitals");
    // auto-ontology-mcp matches keys with lower(trim(..)), so the capitalized key
    // upserts the same row (--known-entities makes it identical, see known_entities.rs).
    assert_eq!(got[0].0.to_lowercase(), got[2].0.to_lowercase());
    // An entity in two documents at different positions.
    let core: Vec<_> = paths[..2]
        .iter()
        .map(|p| org_key_and_id(p, "core platform team"))
        .collect();
    assert_eq!(core[0], core[1]);
}

#[test]
fn a_schema_exported_from_auto_ontology_mcp_is_a_schema() {
    let export = Path::new(FIXTURES).join("export_ontology.json");
    let schema = ontology_engine::cli::load_schema(&export).unwrap();
    let names: Vec<&str> = schema
        .entity_types
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["Organization", "Person", "Project"],
        "built-in tables and concepts are skipped"
    );
    let person = &schema.entity_types[1];
    assert_eq!(person.keys, ["name"]);
    assert_eq!(person.properties["started_on"].prop_type, "date");
    assert_eq!(person.properties["headcount"].prop_type, "integer");
    assert!(person.properties["name"].required);
    assert!(
        !person.properties.contains_key("employer_id"),
        "ref columns are relations"
    );
    let rels: Vec<(&str, &str, &str)> = schema
        .relation_types
        .iter()
        .map(|r| (r.name.as_str(), r.source.as_str(), r.target.as_str()))
        .collect();
    assert_eq!(
        rels,
        [
            ("EMPLOYER", "Person", "Organization"),
            ("LEADS", "Person", "Project"),
            ("OWNER", "Project", "Organization"),
        ]
    );

    // The same document through the API options, and wrapped in the tool reply.
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&export).unwrap()).unwrap();
    let opts = ontology_engine::schema::ExtractionOptions::parse(
        &json!({"schema_mode": "hybrid", "ontology_schema": doc}).to_string(),
    )
    .unwrap();
    assert_eq!(opts.ontology_schema.as_ref(), Some(&schema));
    let reply = json!({"format": "json", "document": doc.to_string(), "terms": 14});
    let opts = ontology_engine::schema::ExtractionOptions::parse(
        &json!({"schema_mode": "hybrid", "ontology_schema": reply}).to_string(),
    )
    .unwrap();
    assert_eq!(opts.ontology_schema.as_ref(), Some(&schema));

    // An extraction under it.
    let out = json_of(&[
        "examples/team.csv",
        "--schema",
        export.to_str().unwrap(),
        "--offline",
    ]);
    assert!(!out["entities"].as_array().unwrap().is_empty());
    assert!(out["relations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["type"] == "LEADS"));
}

/// A partitioned table's key (auto-ontology-mcp AOM-243) travels as a `partition_key` rule
/// in `define_entity.ontology.constraints`, from a dump's rows and from its DDL as
/// `--schema`, and every object still passes the real tool schemas.
#[test]
fn partition_keys_pass_the_tool_schemas() {
    const DUMP: &str = "tests/fixtures/sql/partitioned_dump.sql";
    let dir = tempfile::tempdir().unwrap();
    let csv = dir.path().join("events.csv");
    std::fs::write(&csv, "id,created_at,kind\n10,2024-03-01,signup\n").unwrap();
    for (ctx, args, ty) in [
        ("dump rows", vec![DUMP], "Event"),
        (
            "DDL schema",
            vec![csv.to_str().unwrap(), "--schema", DUMP],
            "Events",
        ),
    ] {
        let mut args = args;
        args.extend(["--offline", "-f", "auto_ontology_mcp"]);
        let out = json_of(&args);
        check_contract(&out, ctx);
        let def = out["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == ty)
            .unwrap_or_else(|| panic!("{ctx}: no {ty}"));
        assert!(
            def["ontology"]["constraints"]
                .as_array()
                .unwrap()
                .contains(&json!({"kind": "partition_key", "target": ty, "params": {"properties": ["created_at"]}})),
            "{ctx}: {def}"
        );
        // Read back: Event, Session and Order all have `HAS_CUSTOMER`, which once gave
        // "duplicate relation type: 'HAS_CUSTOMER_CUSTOMER'".
        let p = dir.path().join("entities.json");
        std::fs::write(&p, out["entities"].to_string()).unwrap();
        let back = ontology_engine::cli::load_schema(&p).unwrap_or_else(|e| panic!("{ctx}: {e}"));
        let et = back.entity_types.iter().find(|e| e.name == ty).unwrap();
        assert_eq!(et.partition_key, ["created_at"], "{ctx}");
    }
}

#[test]
fn define_entity_arguments_round_trip_as_a_schema() {
    let out = json_of(&[
        "examples/team.csv",
        "--schema",
        "examples/team.schema.yaml",
        "--offline",
        "-f",
        "auto_ontology_mcp",
    ]);
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("entities.json");
    std::fs::write(&p, out["entities"].to_string()).unwrap();
    let schema: OntologySchema = ontology_engine::cli::load_schema(&p).unwrap();
    let original =
        ontology_engine::cli::load_schema(Path::new("examples/team.schema.yaml")).unwrap();
    for et in &original.entity_types {
        let got = schema
            .entity_types
            .iter()
            .find(|e| e.name == et.name)
            .unwrap();
        assert_eq!(got.keys, et.keys);
        assert_eq!(
            got.properties.keys().collect::<Vec<_>>(),
            et.properties.keys().collect::<Vec<_>>()
        );
    }
}

const GROUP_B: &str = "tests/fixtures/property_graph/team.csv";
const GROUP_B_SCHEMA: &str = "tests/fixtures/property_graph/team.schema.yaml";

fn warnings(out: &Value) -> Vec<String> {
    out["meta"]["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str().map(str::to_string))
        .collect()
}

fn warning<'a>(ws: &'a [String], kind: &str) -> &'a str {
    ws.iter()
        .find(|w| w.contains(kind))
        .unwrap_or_else(|| panic!("no warning about {kind}: {ws:#?}"))
}

/// What a schema says about types and relations, and the relations extracted under it
/// (by the names of their ends), in a form two runs can be compared in.
fn schema_and_relations(out: &Value) -> (Vec<String>, Vec<String>, Vec<String>) {
    let s = &out["schema"];
    let mut types: Vec<String> = s["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            format!(
                "{} subclass_of={} iri={} ({}) same_as={} keys={}",
                t["name"], t["subclass_of"], t["iri"], t["iri_source"], t["same_as"], t["keys"]
            )
        })
        .collect();
    types.sort();
    let mut rel_types: Vec<String> = s["relation_types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| format!("{} {} -> {}", r["name"], r["source"], r["target"]))
        .collect();
    rel_types.sort();
    let name_of = |id: &Value| -> String {
        out["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| &e["id"] == id)
            .map(|e| e["properties"]["name"].to_string())
            .unwrap_or_default()
    };
    let mut rels: Vec<String> = out["relations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            format!(
                "{} {} -> {}",
                name_of(&r["source_id"]),
                r["type"],
                name_of(&r["target_id"])
            )
        })
        .collect();
    rels.sort();
    (types, rel_types, rels)
}

#[test]
fn store_export_round_trip_keeps_relation_types_and_relations() {
    let original = json_of(&[GROUP_B, "--schema", GROUP_B_SCHEMA, "--offline"]);
    let (types, rel_types, rels) = schema_and_relations(&original);
    assert_eq!(rel_types.len(), 3, "{rel_types:#?}");
    assert_eq!(rels.len(), 8, "{rels:#?}");

    // The output that went into the store carries the schema on its entity Terms.
    let aom = json_of(&[
        GROUP_B,
        "--schema",
        GROUP_B_SCHEMA,
        "--offline",
        "-f",
        "auto_ontology_mcp",
    ]);
    let employee = aom["concepts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Employee")
        .expect("a save_concept for the Employee entity Term");
    let links: Vec<(&str, &str)> = employee["relations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["relation"].as_str().unwrap(),
                r["target"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        links,
        [
            ("is_a", "Staff"),
            ("manages", "Product"),
            ("member_of", "Team")
        ]
    );
    let body = employee["body"].as_str().unwrap();
    assert!(body.contains("- IRI: https://schema.org/Person"), "{body}");
    assert!(
        body.contains("- Same as: http://xmlns.com/foaf/0.1/Person"),
        "{body}"
    );

    // `store_export_group_b.json` is what auto-ontology-mcp's `export_ontology` returned
    // after that output was loaded (see the fixtures README).
    let export = format!("{FIXTURES}/store_export_group_b.json");
    let again = json_of(&[GROUP_B, "--schema", &export, "--offline"]);
    let (types2, rel_types2, rels2) = schema_and_relations(&again);
    assert_eq!(rel_types2, rel_types, "relation types after the store");
    assert_eq!(rels2, rels, "relations after the store");
    assert_eq!(
        types2, types,
        "subclass_of, iri and same_as after the store"
    );

    // Our own output read straight back as a schema says the same.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("aom.json");
    std::fs::write(&p, aom.to_string()).unwrap();
    let direct = json_of(&[GROUP_B, "--schema", p.to_str().unwrap(), "--offline"]);
    let (types3, rel_types3, rels3) = schema_and_relations(&direct);
    assert_eq!((types3, rel_types3, rels3), (types, rel_types, rels));
}

#[test]
fn entity_term_mappings_in_an_export_are_same_as_and_subclass_of() {
    // Groups A and B in one store, then the mappings Meta Ontology Lean writes back:
    // `Person same_as Employee`, `Person is_a Staff`, and a join persons.name = employees.name.
    let export = format!("{FIXTURES}/store_export_with_mappings.json");
    let out = json_of(&[
        GROUP_B,
        "--schema",
        &export,
        "--offline",
        "-f",
        "property_graph",
    ]);
    let types = out["schema"]["entity_types"].as_array().unwrap();
    let person = types.iter().find(|t| t["name"] == "Person").unwrap();
    assert_eq!(person["same_as"], json!(["Employee"]));
    assert_eq!(person["subclass_of"], "Staff");
    let employee = types.iter().find(|t| t["name"] == "Employee").unwrap();
    assert_eq!(employee["subclass_of"], "Staff");
    let rel_types: HashSet<String> = out["schema"]["relation_types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap().to_string())
        .collect();
    for r in ["MANAGES", "MEMBER_OF", "BUILT_BY"] {
        assert!(rel_types.contains(r), "{r}: {rel_types:?}");
    }

    // What the export holds and the reader does not turn into schema, by kind and count.
    let ws = warnings(&out);
    assert!(
        warning(&ws, "table relationships not read (1)").contains("persons.name = employees.name"),
        "{ws:#?}"
    );
    assert!(warning(&ws, "term_relations from a concept not read (16)").contains("Alex Chen"));

    // The same through the library, and through API options.
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&export).unwrap()).unwrap();
    let (schema, w) = ontology_engine::schema::aom::schema_from_aom_with_warnings(&doc).unwrap();
    assert_eq!(w.len(), 2, "{w:#?}");
    let p = schema
        .entity_types
        .iter()
        .find(|e| e.name == "Person")
        .unwrap();
    assert_eq!(p.same_as, ["Employee"]);
    let opts = ontology_engine::schema::ExtractionOptions::parse(
        &json!({"schema_mode": "hybrid", "ontology_schema": doc}).to_string(),
    )
    .unwrap();
    assert_eq!(opts.schema_warnings, w);
}

#[test]
fn store_loss_warnings_name_each_kind_with_its_count() {
    let out = json_of(&[
        GROUP_B,
        "--schema",
        GROUP_B_SCHEMA,
        "--offline",
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&out, "group B");
    let ws = warnings(&out);
    let card = warning(&ws, "cardinality (3)");
    assert!(card.contains("MANAGES one_to_one"), "{card}");
    // `unique Product.name` is kept in `define_entity.columns[].constraints` and
    // `irreflexive MANAGES` (from Employee) on the Employee Term, so no constraint is lost.
    assert!(
        !ws.iter()
            .any(|w| w.contains("the store keeps no constraints")),
        "{ws:#?}"
    );

    // A schema with nothing the store loses adds no warning.
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain.yaml");
    std::fs::write(
        &plain,
        "entity_types:\n  - {name: Employee, properties: {name: {type: string}}, keys: [name]}\n  - {name: Team, properties: {name: {type: string}}, keys: [name]}\nrelation_types:\n  - {name: MEMBER_OF, source: Employee, target: Team}\n",
    )
    .unwrap();
    let out = json_of(&[
        GROUP_B,
        "--schema",
        plain.to_str().unwrap(),
        "--offline",
        "-m",
        "strict",
        "-f",
        "auto_ontology_mcp",
    ]);
    assert!(
        !warnings(&out)
            .iter()
            .any(|w| w.contains("the store keeps no")),
        "{:#?}",
        warnings(&out)
    );
}

#[test]
fn auto_ontology_mcp_includes_held_facts_and_temporal_fields() {
    use ontology_engine::ir::{
        Entity, ExtractionMeta, HeldEnds, HeldFact, HeldReason, Modality, OntologyIR,
        ProposedExtensions, Provenance, Relation, SourceMetadata,
    };
    use std::collections::BTreeMap;

    let schema: OntologySchema = serde_yaml::from_str(
        r#"
entity_types:
  - name: Person
    properties:
      name: { type: string, required: true }
      valid_from: { type: string }
      valid_until: { type: string }
    keys: [name]
  - name: Company
    properties:
      name: { type: string, required: true }
    keys: [name]
relation_types:
  - { name: CEO_OF, source: Person, target: Company }
"#,
    )
    .unwrap();

    let mut person_props = BTreeMap::new();
    person_props.insert("name".into(), json!("Alice Park"));
    person_props.insert("valid_from".into(), json!("2020-01-01"));
    person_props.insert("valid_until".into(), json!("2024-12-31"));

    let mut company_props = BTreeMap::new();
    company_props.insert("name".into(), json!("Acme Corp"));

    let mut rel_props = BTreeMap::new();
    rel_props.insert("valid_from".into(), json!("2020-01-01"));
    rel_props.insert("valid_until".into(), json!("2024-12-31"));

    let mut conflict_prov = Provenance::empty(Modality::Text);
    conflict_prov.evidence = Some("Bob Lee was named CEO of Acme Corp in 2021.".into());
    conflict_prov.verified = Some(true);

    let mut violation_prov = Provenance::empty(Modality::Text);
    violation_prov.evidence = Some("Unknown contractor founded Acme Corp.".into());
    violation_prov.verified = Some(false);

    let ir = OntologyIR {
        meta: ExtractionMeta {
            source_encoding: None,
            source_encoding_method: None,
            entity_typing: None,
            schema_derived_from: None,
            schema_not_exported: None,
            schema_contradictions: Vec::new(),
            property_rule_added: Vec::new(),
            input_modality: Modality::Text,
            schema_mode: ontology_engine::schema::SchemaMode::Strict,
            extraction_strategy: "schema_driven".into(),
            cache_hit: false,
            provider: "offline".into(),
            model_used: "none".into(),
            elapsed_ms: 1,
            cost_usd: None,
            tokens_in: None,
            tokens_out: None,
            ai_calls: None,
            route: Some("deterministic".into()),
            warnings: vec![],
            partial: false,
            source_blake3: None,
            source_tags: BTreeMap::new(),
            verifier: Some("exact".into()),
        },
        schema,
        entities: vec![
            Entity {
                typed_by_source: false,
                lineage: None,
                status: None,
                retracted_reason: None,
                id: "person_1".into(),
                entity_type: "Person".into(),
                properties: person_props,
                aliases: vec![],
                provenance: vec![],
                confidence: Some(1.0),
            },
            Entity {
                typed_by_source: false,
                lineage: None,
                status: None,
                retracted_reason: None,
                id: "company_1".into(),
                entity_type: "Company".into(),
                properties: company_props,
                aliases: vec![],
                provenance: vec![],
                confidence: Some(1.0),
            },
        ],
        relations: vec![Relation {
            roles: Default::default(),
            lineage: None,
            status: None,
            retracted_reason: None,
            id: "rel_1".into(),
            relation_type: "CEO_OF".into(),
            source_id: "person_1".into(),
            target_id: "company_1".into(),
            properties: rel_props,
            provenance: vec![],
            confidence: Some(1.0),
        }],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "Leadership memo".into(),
            kind: "note".into(),
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![],
        held: vec![
            HeldFact {
                kind: "relation".into(),
                fact_type: "CEO_OF".into(),
                name: "Bob Lee -> Acme Corp".into(),
                reason: HeldReason::Conflict,
                confidence: Some(0.9),
                provenance: Some(conflict_prov),
                detail: Some(json!({"candidates": ["Alice Park", "Bob Lee"]})),
                ends: HeldEnds {
                    source_id: None,
                    target_id: Some("company_1".into()),
                    source_type: Some("Person".into()),
                    target_type: Some("Company".into()),
                    source_name: Some("Bob Lee".into()),
                    target_name: Some("Acme Corp".into()),
                },
            },
            HeldFact {
                kind: "relation".into(),
                fact_type: "FOUNDED".into(),
                name: "Unknown Contractor -> Acme Corp".into(),
                reason: HeldReason::SchemaViolation,
                confidence: Some(0.7),
                provenance: Some(violation_prov),
                detail: None,
                ends: HeldEnds {
                    source_id: None,
                    target_id: Some("company_1".into()),
                    source_type: Some("Person".into()),
                    target_type: Some("Company".into()),
                    source_name: Some("Unknown Contractor".into()),
                    target_name: Some("Acme Corp".into()),
                },
            },
        ],
    };

    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);
    // Existing contract fields remain intact and valid against the tool JSON schemas.
    for key in [
        "meta", "source", "entities", "records", "concepts", "passages", "glossary", "held",
    ] {
        assert!(out.get(key).is_some(), "missing top-level key `{key}`");
    }
    check_contract(&out, "held and temporal");

    // Records preserve valid_from / valid_until and also emit AOM-186 _valid_from / _valid_until.
    let person_rec = out["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["entity"] == "Person")
        .unwrap()["records"][0]
        .clone();
    assert_eq!(person_rec["valid_from"], "2020-01-01");
    assert_eq!(person_rec["valid_until"], "2024-12-31");
    assert_eq!(person_rec["_valid_from"], "2020-01-01");
    assert_eq!(person_rec["_valid_until"], "2024-12-31");

    // Concept relations preserve valid_from / valid_until.
    let alice = out["concepts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Alice Park")
        .unwrap();
    let ceo_rel = &alice["relations"][0];
    assert_eq!(ceo_rel["relation"], "ceo_of");
    assert_eq!(ceo_rel["target"], "Acme Corp");
    assert_eq!(ceo_rel["valid_from"], "2020-01-01");
    assert_eq!(ceo_rel["valid_until"], "2024-12-31");

    // Top-level held array carries conflict and schema_violation facts with all required fields.
    let held = out["held"].as_array().unwrap();
    assert_eq!(held.len(), 2);

    let conflict = &held[0];
    assert_eq!(conflict["kind"], "relation");
    assert_eq!(conflict["type"], "CEO_OF");
    assert_eq!(conflict["name"], "Bob Lee -> Acme Corp");
    assert_eq!(conflict["reason"], "conflict");
    assert_eq!(
        conflict["quote"],
        "Bob Lee was named CEO of Acme Corp in 2021."
    );
    assert_eq!(conflict["source_name"], "Bob Lee");
    assert_eq!(conflict["target_name"], "Acme Corp");
    assert_eq!(conflict["source_type"], "Person");
    assert_eq!(conflict["target_type"], "Company");

    let violation = &held[1];
    assert_eq!(violation["kind"], "relation");
    assert_eq!(violation["type"], "FOUNDED");
    assert_eq!(violation["name"], "Unknown Contractor -> Acme Corp");
    assert_eq!(violation["reason"], "schema_violation");
    assert_eq!(violation["quote"], "Unknown contractor founded Acme Corp.");
    assert_eq!(violation["source_name"], "Unknown Contractor");
    assert_eq!(violation["target_name"], "Acme Corp");
    assert_eq!(violation["source_type"], "Person");
    assert_eq!(violation["target_type"], "Company");
}

#[test]
fn contract_1_3_round_trips_define_entity_ontology_column_constraints_and_source_authority() {
    use ontology_engine::ir::{
        Entity, ExtractionMeta, Modality, OntologyIR, ProposedExtensions, SourceMetadata,
    };
    use std::collections::BTreeMap;

    let schema: OntologySchema = serde_yaml::from_str(
        r#"
entity_types:
  - name: Agent
    properties:
      name: { type: string, required: true }
  - name: Person
    subclass_of: Agent
    disjoint_with: [Organization]
    iri: https://schema.org/Person
    iri_source: user
    same_as: [http://xmlns.com/foaf/0.1/Person]
    keys: [email]
    properties:
      name: { type: string, required: true }
      email: { type: string, required: true }
      salary: { type: number, unit: USD }
  - name: Organization
    disjoint_with: [Person]
    keys: [name]
    properties:
      name: { type: string, required: true }
relation_types:
  - { name: WORKS_AT, source: Person, target: Organization }
constraints:
  - { kind: unique, target: Person.email }
  - { kind: pattern, target: Person.email, params: { pattern: "^[^@]+@[^@]+$" } }
  - { kind: range, target: Person.salary, params: { min: 0 } }
  - { kind: relation_count, target: Person, params: { relation: WORKS_AT, min: 1 } }
"#,
    )
    .unwrap();

    let mut person_props = BTreeMap::new();
    person_props.insert("name".into(), json!("Alice Park"));
    person_props.insert("email".into(), json!("alice@example.com"));
    person_props.insert("salary".into(), json!(120000));

    let mut tags = BTreeMap::new();
    tags.insert("authority".into(), "primary".into());
    tags.insert("department".into(), "hr".into());

    let ir = OntologyIR {
        meta: ExtractionMeta {
            source_encoding: None,
            source_encoding_method: None,
            entity_typing: None,
            schema_derived_from: None,
            schema_not_exported: None,
            schema_contradictions: Vec::new(),
            property_rule_added: Vec::new(),
            input_modality: Modality::Text,
            schema_mode: ontology_engine::schema::SchemaMode::Strict,
            extraction_strategy: "schema_driven".into(),
            cache_hit: false,
            provider: "offline".into(),
            model_used: "none".into(),
            elapsed_ms: 1,
            cost_usd: None,
            tokens_in: None,
            tokens_out: None,
            ai_calls: None,
            route: Some("deterministic".into()),
            warnings: vec![],
            partial: false,
            source_blake3: None,
            source_tags: tags.clone(),
            verifier: Some("exact".into()),
        },
        schema,
        entities: vec![Entity {
            typed_by_source: false,
            lineage: None,
            status: None,
            retracted_reason: None,
            id: "person_1".into(),
            entity_type: "Person".into(),
            properties: person_props,
            aliases: vec![],
            provenance: vec![],
            confidence: Some(1.0),
        }],
        relations: vec![],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "HR Directory".into(),
            kind: "note".into(),
            tags,
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![],
        held: vec![],
    };

    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);
    check_contract(&out, "contract 1.3 ontology + authority");

    // source.authority is emitted alongside source.tags.
    assert_eq!(out["source"]["authority"], "primary");
    assert_eq!(out["source"]["tags"]["authority"], "primary");
    assert_eq!(out["source"]["tags"]["department"], "hr");

    let entities = out["entities"].as_array().unwrap();
    // Agent has no type-level ontology rules -> no empty `ontology` object.
    let agent = entities.iter().find(|e| e["name"] == "Agent").unwrap();
    assert!(
        agent.get("ontology").is_none(),
        "empty ontology must be omitted: {agent}"
    );

    // Person has ontology block and column key/constraints.
    let person = entities.iter().find(|e| e["name"] == "Person").unwrap();
    assert_eq!(person["ontology"]["subclass_of"], "Agent");
    assert_eq!(person["ontology"]["disjoint_with"], json!(["Organization"]));
    assert_eq!(person["ontology"]["key"], json!(["email"]));
    assert_eq!(person["ontology"]["iri"], "https://schema.org/Person");
    assert_eq!(
        person["ontology"]["same_as"],
        json!(["http://xmlns.com/foaf/0.1/Person"])
    );
    assert_eq!(
        person["ontology"]["constraints"].as_array().unwrap().len(),
        1
    );

    let cols = person["columns"].as_array().unwrap();
    let email_col = cols.iter().find(|c| c["name"] == "email").unwrap();
    assert_eq!(email_col["key"], true);
    assert_eq!(email_col["constraints"].as_array().unwrap().len(), 2);
    let salary_col = cols.iter().find(|c| c["name"] == "salary").unwrap();
    assert_eq!(salary_col["constraints"].as_array().unwrap().len(), 1);

    // All entity/column constraints were preserved -> no store loss warning about constraints.
    assert!(
        !warnings(&out).iter().any(|w| w.contains("no constraints")),
        "{:#?}",
        warnings(&out)
    );

    // Round-trip: serialize -> schema_from_aom preserves ontology rules and column constraints.
    let (back, back_warnings) =
        ontology_engine::schema::aom::schema_from_aom_with_warnings(&out).unwrap();
    assert!(back_warnings.is_empty(), "{back_warnings:#?}");
    back.validate().unwrap();
    let back_person = back
        .entity_types
        .iter()
        .find(|e| e.name == "Person")
        .unwrap();
    assert_eq!(back_person.subclass_of.as_deref(), Some("Agent"));
    assert_eq!(back_person.disjoint_with, ["Organization"]);
    assert_eq!(back_person.keys, ["email"]);
    assert_eq!(
        back_person.iri.as_deref(),
        Some("https://schema.org/Person")
    );
    assert_eq!(back_person.same_as, ["http://xmlns.com/foaf/0.1/Person"]);
    assert_eq!(back.constraints.len(), 4, "{:#?}", back.constraints);
}

fn temporal_test_schema() -> OntologySchema {
    serde_yaml::from_str(
        r#"
entity_types:
  - name: Person
    properties:
      name: { type: string, required: true }
      valid_from: { type: string }
      valid_until: { type: string }
    keys: [name]
  - name: Company
    properties:
      name: { type: string, required: true }
    keys: [name]
relation_types:
  - { name: WORKS_AT, source: Person, target: Company }
"#,
    )
    .unwrap()
}

fn temporal_test_meta() -> ontology_engine::ir::ExtractionMeta {
    use ontology_engine::ir::{ExtractionMeta, Modality};
    use std::collections::BTreeMap;

    ExtractionMeta {
        source_encoding: None,
        source_encoding_method: None,
        entity_typing: None,
        schema_derived_from: None,
        schema_not_exported: None,
        schema_contradictions: Vec::new(),
        property_rule_added: Vec::new(),
        input_modality: Modality::Text,
        schema_mode: ontology_engine::schema::SchemaMode::Strict,
        extraction_strategy: "schema_driven".into(),
        cache_hit: false,
        provider: "offline".into(),
        model_used: "none".into(),
        elapsed_ms: 1,
        cost_usd: None,
        tokens_in: None,
        tokens_out: None,
        ai_calls: None,
        route: Some("deterministic".into()),
        warnings: vec![],
        partial: false,
        source_blake3: None,
        source_tags: BTreeMap::new(),
        verifier: Some("exact".into()),
    }
}

#[test]
fn temporal_metadata_normalizes_valid_formats_on_records_and_relations() {
    use ontology_engine::ir::{Entity, OntologyIR, ProposedExtensions, Relation, SourceMetadata};
    use std::collections::BTreeMap;

    // The updated RelationInput fixture accepts integer and string temporal values.
    let schemas = tool_schemas();
    assert_valid(
        "save_concept",
        &json!({
            "name": "Alice",
            "relations": [{
                "relation": "works_at",
                "target": "Acme Corp",
                "valid_from": 2020,
                "valid_until": "2024-06"
            }]
        }),
        &schemas,
    );

    let make_person = |id: &str, name: &str, vf: Value, vu: Value| {
        let mut props = BTreeMap::new();
        props.insert("name".into(), json!(name));
        props.insert("valid_from".into(), vf);
        props.insert("valid_until".into(), vu);
        Entity {
            typed_by_source: false,
            lineage: None,
            status: None,
            retracted_reason: None,
            id: id.into(),
            entity_type: "Person".into(),
            properties: props,
            aliases: vec![],
            provenance: vec![],
            confidence: Some(1.0),
        }
    };
    let make_rel = |id: &str, src: &str, vf: Value, vu: Value| {
        let mut props = BTreeMap::new();
        props.insert("valid_from".into(), vf);
        props.insert("valid_until".into(), vu);
        Relation {
            roles: Default::default(),
            lineage: None,
            status: None,
            retracted_reason: None,
            id: id.into(),
            relation_type: "WORKS_AT".into(),
            source_id: src.into(),
            target_id: "company_1".into(),
            properties: props,
            provenance: vec![],
            confidence: Some(1.0),
        }
    };

    let mut company_props = BTreeMap::new();
    company_props.insert("name".into(), json!("Acme Corp"));

    let ir = OntologyIR {
        meta: temporal_test_meta(),
        schema: temporal_test_schema(),
        entities: vec![
            make_person("p1", "Alice", json!(2020), json!("2024-6")),
            make_person("p2", "Bob", json!("2020"), json!("2024/3/5")),
            make_person(
                "p3",
                "Cara",
                json!("2024.3.5"),
                json!("2024-03-05T14:30:00Z"),
            ),
            Entity {
                typed_by_source: false,
                lineage: None,
                status: None,
                retracted_reason: None,
                id: "company_1".into(),
                entity_type: "Company".into(),
                properties: company_props,
                aliases: vec![],
                provenance: vec![],
                confidence: Some(1.0),
            },
        ],
        relations: vec![
            make_rel("r1", "p1", json!(2020), json!("2024-6")),
            make_rel("r2", "p2", json!("2020"), json!("2024/3/5")),
            make_rel("r3", "p3", json!("2024.3.5"), json!("2024-03-05 14:30")),
        ],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "Temporal valid".into(),
            kind: "note".into(),
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![],
        held: vec![],
    };

    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);
    check_contract(&out, "temporal valid");

    let person_rows = out["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["entity"] == "Person")
        .unwrap()["records"]
        .as_array()
        .unwrap();
    let row_by_name = |name: &str| {
        person_rows
            .iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("missing record for {name}"))
    };
    assert_eq!(row_by_name("Alice")["_valid_from"], "2020");
    assert_eq!(row_by_name("Alice")["_valid_until"], "2024-06");
    assert_eq!(row_by_name("Bob")["_valid_from"], "2020");
    assert_eq!(row_by_name("Bob")["_valid_until"], "2024-03-05");
    assert_eq!(row_by_name("Cara")["_valid_from"], "2024-03-05");
    assert_eq!(row_by_name("Cara")["_valid_until"], "2024-03-05T14:30:00Z");

    let rel_by_concept = |name: &str| {
        &out["concepts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()["relations"][0]
    };
    assert_eq!(rel_by_concept("Alice")["valid_from"], "2020");
    assert_eq!(rel_by_concept("Alice")["valid_until"], "2024-06");
    assert_eq!(rel_by_concept("Bob")["valid_from"], "2020");
    assert_eq!(rel_by_concept("Bob")["valid_until"], "2024-03-05");
    assert_eq!(rel_by_concept("Cara")["valid_from"], "2024-03-05");
    assert_eq!(rel_by_concept("Cara")["valid_until"], "2024-03-05T14:30:00");

    assert!(
        !warnings(&out)
            .iter()
            .any(|w| w.contains("omitted invalid temporal metadata")),
        "unexpected temporal warnings: {:#?}",
        warnings(&out)
    );
}

#[test]
fn temporal_metadata_omits_invalid_values_preserves_raw_and_warns() {
    use ontology_engine::ir::{Entity, OntologyIR, ProposedExtensions, Relation, SourceMetadata};
    use std::collections::BTreeMap;

    let make_person = |id: &str, name: &str, vf: Value, vu: Value| {
        let mut props = BTreeMap::new();
        props.insert("name".into(), json!(name));
        props.insert("valid_from".into(), vf);
        props.insert("valid_until".into(), vu);
        Entity {
            typed_by_source: false,
            lineage: None,
            status: None,
            retracted_reason: None,
            id: id.into(),
            entity_type: "Person".into(),
            properties: props,
            aliases: vec![],
            provenance: vec![],
            confidence: Some(1.0),
        }
    };
    let make_rel = |id: &str, src: &str, vf: Value, vu: Value| {
        let mut props = BTreeMap::new();
        props.insert("valid_from".into(), vf);
        props.insert("valid_until".into(), vu);
        Relation {
            roles: Default::default(),
            lineage: None,
            status: None,
            retracted_reason: None,
            id: id.into(),
            relation_type: "WORKS_AT".into(),
            source_id: src.into(),
            target_id: "company_1".into(),
            properties: props,
            provenance: vec![],
            confidence: Some(1.0),
        }
    };

    let mut company_props = BTreeMap::new();
    company_props.insert("name".into(), json!("Acme Corp"));

    let ir = OntologyIR {
        meta: temporal_test_meta(),
        schema: temporal_test_schema(),
        entities: vec![
            make_person("p1", "BadBool", json!(true), json!("2020-13")),
            make_person("p2", "BadMonth", json!("2020-00"), json!("present")),
            make_person("p3", "BadEmpty", json!(""), json!("not-a-date")),
            make_person("p4", "BadCal", json!("2024-02-30"), json!(2020.5)),
            Entity {
                typed_by_source: false,
                lineage: None,
                status: None,
                retracted_reason: None,
                id: "company_1".into(),
                entity_type: "Company".into(),
                properties: company_props,
                aliases: vec![],
                provenance: vec![],
                confidence: Some(1.0),
            },
        ],
        relations: vec![
            make_rel("r1", "p1", json!(true), json!("2020-13")),
            make_rel("r2", "p2", json!("2020-00"), json!("present")),
            make_rel("r3", "p3", json!(""), json!("not-a-date")),
        ],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "Temporal invalid".into(),
            kind: "note".into(),
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![],
        held: vec![],
    };

    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);
    check_contract(&out, "temporal invalid");

    let person_rows = out["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["entity"] == "Person")
        .unwrap()["records"]
        .as_array()
        .unwrap();
    let row_by_name = |name: &str| {
        person_rows
            .iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("missing record for {name}"))
    };
    for (name, raw_vf, raw_vu) in [
        ("BadBool", json!(true), json!("2020-13")),
        ("BadMonth", json!("2020-00"), json!("present")),
        ("BadEmpty", json!(""), json!("not-a-date")),
        ("BadCal", json!("2024-02-30"), json!(2020.5)),
    ] {
        let row = row_by_name(name);
        assert!(
            row.get("_valid_from").is_none(),
            "{name} should omit _valid_from: {row}"
        );
        assert!(
            row.get("_valid_until").is_none(),
            "{name} should omit _valid_until: {row}"
        );
        assert_eq!(
            row["valid_from"], raw_vf,
            "{name} should keep raw valid_from"
        );
        assert_eq!(
            row["valid_until"], raw_vu,
            "{name} should keep raw valid_until"
        );
    }

    let rel_by_concept = |name: &str| {
        &out["concepts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()["relations"][0]
    };
    for (name, raw_vf, raw_vu) in [
        ("BadBool", json!(true), json!("2020-13")),
        ("BadMonth", json!("2020-00"), json!("present")),
        ("BadEmpty", json!(""), json!("not-a-date")),
    ] {
        let rel = rel_by_concept(name);
        assert!(
            rel.get("valid_from").is_none(),
            "{name} relation should omit valid_from: {rel}"
        );
        assert!(
            rel.get("valid_until").is_none(),
            "{name} relation should omit valid_until: {rel}"
        );
        assert_eq!(
            rel["properties"]["valid_from"], raw_vf,
            "{name} relation should preserve raw properties.valid_from"
        );
        assert_eq!(
            rel["properties"]["valid_until"], raw_vu,
            "{name} relation should preserve raw properties.valid_until"
        );
    }

    let ws = warnings(&out);
    let w = warning(&ws, "omitted invalid temporal metadata");
    for needle in [
        "true",
        "\"2020-13\"",
        "\"2020-00\"",
        "\"present\"",
        "\"not-a-date\"",
        "\"\"",
    ] {
        assert!(w.contains(needle), "warning missing {needle}: {w}");
    }
}

#[test]
fn v0_8_0_tool_schemas_enforce_real_constraints() {
    let schemas = tool_schemas();

    // `define_entity.columns[].cardinality` rejects string values (expects integer/object/null).
    let mut errs = Vec::new();
    validate(
        &schemas["define_entity"],
        &json!({
            "name": "Person",
            "table": "persons",
            "columns": [{
                "name": "email",
                "type": "text",
                "cardinality": "one_to_one"
            }]
        }),
        "define_entity",
        &mut errs,
    );
    assert!(
        !errs.is_empty(),
        "define_entity.columns[].cardinality must reject strings"
    );

    // `save_passages.passages[].status` rejects values outside the 5-state enum.
    errs.clear();
    validate(
        &schemas["save_passages"],
        &json!({
            "passages": [{
                "text": "Example passage",
                "kind": "quote",
                "status": "archived"
            }]
        }),
        "save_passages",
        &mut errs,
    );
    assert!(
        !errs.is_empty(),
        "save_passages.passages[].status must reject unknown status"
    );

    // Valid v0.8.0 shapes:
    // - `define_entity.ontology.key: true`
    // - `define_entity.columns[].subclass_of: ["A", "B"]`
    // - `define_entity.columns[].enum: [1, "a"]`
    assert_valid(
        "define_entity",
        &json!({
            "name": "Item",
            "table": "items",
            "ontology": {
                "key": true
            },
            "columns": [{
                "name": "code",
                "type": "text",
                "subclass_of": ["A", "B"],
                "enum": [1, "a"]
            }]
        }),
        &schemas,
    );

    // `source.tags` accepts `list[str]` as well as `dict[str, Any]`.
    assert_valid(
        "add_records",
        &json!({
            "entity": "Item",
            "records": [{"code": "a"}],
            "source": {
                "title": "Catalog",
                "kind": "note",
                "tags": ["official"]
            }
        }),
        &schemas,
    );
    assert_valid(
        "save_passages",
        &json!({
            "passages": [{
                "text": "Official catalog",
                "kind": "quote",
                "status": "authorized"
            }],
            "source": {
                "title": "Catalog",
                "kind": "note",
                "tags": ["official"]
            }
        }),
        &schemas,
    );
}

#[test]
fn temporal_metadata_normalizes_fullwidth_digits_on_records_and_relations() {
    use ontology_engine::ir::{Entity, OntologyIR, ProposedExtensions, Relation, SourceMetadata};
    use std::collections::BTreeMap;

    let make_person = |id: &str, name: &str, vf: Value, vu: Value| {
        let mut props = BTreeMap::new();
        props.insert("name".into(), json!(name));
        props.insert("valid_from".into(), vf);
        props.insert("valid_until".into(), vu);
        Entity {
            typed_by_source: false,
            lineage: None,
            status: None,
            retracted_reason: None,
            id: id.into(),
            entity_type: "Person".into(),
            properties: props,
            aliases: vec![],
            provenance: vec![],
            confidence: Some(1.0),
        }
    };
    let make_rel = |id: &str, src: &str, vf: Value, vu: Value| {
        let mut props = BTreeMap::new();
        props.insert("valid_from".into(), vf);
        props.insert("valid_until".into(), vu);
        Relation {
            roles: Default::default(),
            lineage: None,
            status: None,
            retracted_reason: None,
            id: id.into(),
            relation_type: "WORKS_AT".into(),
            source_id: src.into(),
            target_id: "company_1".into(),
            properties: props,
            provenance: vec![],
            confidence: Some(1.0),
        }
    };

    let mut company_props = BTreeMap::new();
    company_props.insert("name".into(), json!("Acme Corp"));

    let ir = OntologyIR {
        meta: temporal_test_meta(),
        schema: temporal_test_schema(),
        entities: vec![
            make_person("p1", "Alice", json!("２０２０"), json!("２０２４-０６")),
            make_person(
                "p2",
                "Bob",
                json!("２０２４/３/５"),
                json!("２０２４－１２－３１"),
            ),
            make_person(
                "p3",
                "InvalidFw",
                json!("２０２４-１３"),
                json!("２０２４-０２-３０"),
            ),
            Entity {
                typed_by_source: false,
                lineage: None,
                status: None,
                retracted_reason: None,
                id: "company_1".into(),
                entity_type: "Company".into(),
                properties: company_props,
                aliases: vec![],
                provenance: vec![],
                confidence: Some(1.0),
            },
        ],
        relations: vec![
            make_rel("r1", "p1", json!("２０２０"), json!("２０２４-０６")),
            make_rel(
                "r2",
                "p2",
                json!("２０２４/３/５"),
                json!("２０２４－１２－３１"),
            ),
            make_rel(
                "r3",
                "p3",
                json!("２０２４-１３"),
                json!("２０２４-０２-３０"),
            ),
        ],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "Temporal fullwidth".into(),
            kind: "note".into(),
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![],
        held: vec![],
    };

    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);
    check_contract(&out, "temporal fullwidth");

    let person_rows = out["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["entity"] == "Person")
        .unwrap()["records"]
        .as_array()
        .unwrap();
    let row_by_name = |name: &str| {
        person_rows
            .iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("missing record for {name}"))
    };
    assert_eq!(row_by_name("Alice")["_valid_from"], "2020");
    assert_eq!(row_by_name("Alice")["_valid_until"], "2024-06");
    assert_eq!(row_by_name("Bob")["_valid_from"], "2024-03-05");
    assert_eq!(row_by_name("Bob")["_valid_until"], "2024-12-31");
    assert!(row_by_name("InvalidFw").get("_valid_from").is_none());
    assert!(row_by_name("InvalidFw").get("_valid_until").is_none());

    let rel_by_concept = |name: &str| {
        &out["concepts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()["relations"][0]
    };
    assert_eq!(rel_by_concept("Alice")["valid_from"], "2020");
    assert_eq!(rel_by_concept("Alice")["valid_until"], "2024-06");
    assert_eq!(rel_by_concept("Bob")["valid_from"], "2024-03-05");
    assert_eq!(rel_by_concept("Bob")["valid_until"], "2024-12-31");
    assert!(rel_by_concept("InvalidFw").get("valid_from").is_none());
    assert!(rel_by_concept("InvalidFw").get("valid_until").is_none());
}

#[test]
fn trilogy_audit_rules_pattern() {
    use ontology_engine::ir::{Entity, OntologyIR, ProposedExtensions, SourceMetadata};
    use ontology_engine::schema::aom::schema_from_aom_with_warnings;
    use ontology_engine::schema::{EntityTypeDef, PropertyDef, SchemaConstraint};
    use std::collections::BTreeMap;

    let mut props = BTreeMap::new();
    props.insert(
        "email".to_string(),
        PropertyDef {
            prop_type: "string".to_string(),
            required: true,
            description: Some("Contact email".to_string()),
            enum_values: None,
            unit: None,
            aliases: Vec::new(),
        },
    );
    props.insert(
        "status".to_string(),
        PropertyDef {
            prop_type: "string".to_string(),
            required: true,
            description: None,
            enum_values: Some(vec!["active".to_string(), "closed".to_string()]),
            unit: None,
            aliases: Vec::new(),
        },
    );

    let schema = OntologySchema {
        entity_types: vec![EntityTypeDef {
            name: "Customer".to_string(),
            description: Some("Customer entity".to_string()),
            properties: props,
            keys: vec!["email".to_string()],
            synonyms: vec![],
            iri: None,
            iri_source: None,
            same_as: vec![],
            subclass_of: None,
            disjoint_with: vec![],
            partition_key: Vec::new(),
            implied_name: false,
            related_synonyms: Vec::new(),
            broad_synonyms: Vec::new(),
            narrow_synonyms: Vec::new(),
            label: None,
        }],
        relation_types: vec![],
        constraints: vec![SchemaConstraint {
            kind: "pattern".to_string(),
            target: "Customer.email".to_string(),
            params: json!({"pattern": "^[^@]+@[^@]+$"}),
        }],
        saved_queries: Vec::new(),
    };
    schema.validate().unwrap();

    let mut ent_props = BTreeMap::new();
    ent_props.insert("email".to_string(), json!("alice@example.com"));
    ent_props.insert("status".to_string(), json!("active"));

    let ir = OntologyIR {
        schema,
        entities: vec![Entity {
            typed_by_source: false,
            lineage: None,
            status: None,
            retracted_reason: None,
            id: "customer_1".into(),
            entity_type: "Customer".into(),
            properties: ent_props,
            aliases: vec![],
            provenance: vec![],
            confidence: Some(1.0),
        }],
        relations: vec![],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "Trilogy pattern audit".into(),
            kind: "note".into(),
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![],
        held: vec![],
        meta: temporal_test_meta(),
    };

    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);

    // 1. Top-level keys consumed by auto-ontology-mcp trilogy.py::ingest_ontology_anything.
    for key in [
        "source", "entities", "records", "concepts", "passages", "glossary", "held",
    ] {
        assert!(
            out.get(key).is_some(),
            "missing top-level key `{key}` in auto_ontology_mcp output"
        );
    }

    // 2. tool_schemas.json contract validation passes.
    check_contract(&out, "trilogy_audit_rules_pattern");

    // 3. `define_entity` column constraints carry top-level `"pattern"` string for audit_rules().
    let customer = out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "Customer")
        .expect("Customer define_entity");
    let cols = customer["columns"].as_array().unwrap();
    let email_col = cols.iter().find(|c| c["name"] == "email").unwrap();
    assert_eq!(email_col["required"], true);
    let constraints = email_col["constraints"].as_array().unwrap();
    assert_eq!(constraints.len(), 1);
    assert_eq!(constraints[0]["kind"], "pattern");
    assert_eq!(constraints[0]["pattern"], "^[^@]+@[^@]+$");
    assert_eq!(constraints[0]["params"]["pattern"], "^[^@]+@[^@]+$");

    let status_col = cols.iter().find(|c| c["name"] == "status").unwrap();
    assert_eq!(status_col["required"], true);
    assert_eq!(status_col["enum_values"], json!(["active", "closed"]));

    // 4. Round-trip through schema_from_aom_with_warnings preserves the pattern constraint losslessly.
    let (roundtrip, warnings) = schema_from_aom_with_warnings(&out).unwrap();
    assert!(
        warnings.is_empty(),
        "unexpected roundtrip warnings: {warnings:?}"
    );
    roundtrip.validate().unwrap();
    assert!(
        roundtrip.constraints.iter().any(|c| {
            c.kind == "pattern"
                && c.target == "Customer.email"
                && c.params.get("pattern").and_then(Value::as_str) == Some("^[^@]+@[^@]+$")
        }),
        "pattern constraint lost on roundtrip: {:?}",
        roundtrip.constraints
    );
}

#[test]
fn source_uri_propagates_and_validates_against_schema() {
    use ontology_engine::ir::{OntologyIR, ProposedExtensions, SourceMetadata};

    // 1. Direct SourceMetadata.uri serializes to source.uri and passes schema validation.
    let ir = OntologyIR {
        meta: temporal_test_meta(),
        schema: temporal_test_schema(),
        entities: vec![],
        relations: vec![],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "Team Spec".into(),
            kind: "text".into(),
            uri: Some("  https://example.com/specs/team.md  ".into()),
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![],
        held: vec![],
    };
    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);
    assert_eq!(out["source"]["uri"], "https://example.com/specs/team.md");
    check_contract(&out, "direct SourceMetadata.uri");

    // 2. CLI `--source-uri` sets source.uri.
    let cli_uri = json_of(&[
        "examples/team.csv",
        "--schema",
        "examples/team.schema.yaml",
        "--offline",
        "--source-uri",
        "https://example.com/team.csv",
        "-f",
        "auto_ontology_mcp",
    ]);
    assert_eq!(cli_uri["source"]["uri"], "https://example.com/team.csv");
    check_contract(&cli_uri, "CLI --source-uri");

    // 3. CLI `--source-tag uri=...` promotes to source.uri.
    let tag_uri = json_of(&[
        "examples/team.csv",
        "--schema",
        "examples/team.schema.yaml",
        "--offline",
        "--source-tag",
        "uri=https://example.com/from-tag.csv",
        "-f",
        "auto_ontology_mcp",
    ]);
    assert_eq!(tag_uri["source"]["uri"], "https://example.com/from-tag.csv");
    check_contract(&tag_uri, "CLI --source-tag uri");

    // 4. Without uri or tag, source.uri is omitted.
    let no_uri = json_of(&[
        "examples/team.csv",
        "--schema",
        "examples/team.schema.yaml",
        "--offline",
        "-f",
        "auto_ontology_mcp",
    ]);
    assert!(
        no_uri["source"].get("uri").is_none(),
        "source.uri should be omitted when unset: {}",
        no_uri["source"]
    );
}

#[test]
fn empty_passages_and_blank_source_preserve_trilogy_parse_payload_invariants() {
    use ontology_engine::ir::{Entity, OntologyIR, Passage, ProposedExtensions, SourceMetadata};
    use std::collections::BTreeMap;

    let mut blank_props = BTreeMap::new();
    blank_props.insert("name".into(), json!("   "));

    let mut valid_props = BTreeMap::new();
    valid_props.insert("name".into(), json!("Alice"));

    let ir = OntologyIR {
        meta: temporal_test_meta(),
        schema: temporal_test_schema(),
        entities: vec![
            Entity {
                typed_by_source: false,
                lineage: None,
                status: None,
                retracted_reason: None,
                id: "   ".into(),
                entity_type: "   ".into(),
                properties: blank_props,
                aliases: vec![],
                provenance: vec![],
                confidence: Some(1.0),
            },
            Entity {
                typed_by_source: false,
                lineage: None,
                status: None,
                retracted_reason: None,
                id: "p1".into(),
                entity_type: "Person".into(),
                properties: valid_props,
                aliases: vec![],
                provenance: vec![],
                confidence: Some(1.0),
            },
        ],
        relations: vec![],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "   ".into(),
            kind: "text".into(),
            uri: None,
            ..Default::default()
        },
        passages: vec![
            Passage {
                text: "".into(),
                kind: "quote".into(),
                heading: None,
                locator: "p0".into(),
                terms: vec![],
            },
            Passage {
                text: "   \n\t  ".into(),
                kind: "quote".into(),
                heading: None,
                locator: "p1".into(),
                terms: vec![],
            },
            Passage {
                text: "Alice works at Acme Corp.".into(),
                kind: "quote".into(),
                heading: None,
                locator: "p2".into(),
                terms: vec!["Alice".into()],
            },
        ],
        glossary: vec![],
        held: vec![],
    };

    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);
    check_contract(&out, "empty passages and blank source");
    let passages = out["passages"].as_array().unwrap();
    assert_eq!(passages.len(), 1, "blank passages must be filtered out");
    assert_eq!(passages[0]["text"], "Alice works at Acme Corp.");
    assert_eq!(
        out["source"]["title"], "text",
        "non-empty fallback title required when passages exist and title/uri are blank"
    );
}

#[test]
fn rust_unicode_pattern_constraints_serialize_and_roundtrip() {
    use ontology_engine::ir::{Entity, OntologyIR, ProposedExtensions, SourceMetadata};
    use ontology_engine::schema::aom::schema_from_aom_with_warnings;
    use ontology_engine::schema::{EntityTypeDef, PropertyDef, SchemaConstraint};
    use std::collections::BTreeMap;

    let patterns = [
        ("upper_code", r"^\p{Lu}+$"),
        ("non_digit_tag", r"^\P{N}+$"),
        ("decimal_id", r"^\p{gc=Nd}+$"),
        ("han_label", r"^\p{Han}+$"),
        ("negated_letter", r"^\p{^L}+$"),
        ("double_neg_num", r"^\P{^N}+$"),
    ];

    let mut props = BTreeMap::new();
    let mut constraints = Vec::new();
    for (col, pat) in patterns {
        props.insert(
            col.to_string(),
            PropertyDef {
                prop_type: "string".to_string(),
                required: true,
                description: None,
                enum_values: None,
                unit: None,
                aliases: Vec::new(),
            },
        );
        constraints.push(SchemaConstraint {
            kind: "pattern".to_string(),
            target: format!("CodeItem.{col}"),
            params: json!({"pattern": pat}),
        });
    }

    let schema = OntologySchema {
        entity_types: vec![EntityTypeDef {
            name: "CodeItem".to_string(),
            description: Some("Unicode pattern test item".to_string()),
            properties: props,
            keys: vec!["upper_code".to_string()],
            synonyms: vec![],
            iri: None,
            iri_source: None,
            same_as: vec![],
            subclass_of: None,
            disjoint_with: vec![],
            partition_key: Vec::new(),
            implied_name: false,
            related_synonyms: Vec::new(),
            broad_synonyms: Vec::new(),
            narrow_synonyms: Vec::new(),
            label: None,
        }],
        relation_types: vec![],
        constraints,
        saved_queries: Vec::new(),
    };
    schema.validate().unwrap();

    let mut ent_props = BTreeMap::new();
    ent_props.insert("upper_code".into(), json!("ABC"));
    ent_props.insert("non_digit_tag".into(), json!("alpha"));
    ent_props.insert("decimal_id".into(), json!("12345"));
    ent_props.insert("han_label".into(), json!("漢字"));
    ent_props.insert("negated_letter".into(), json!("123-!"));
    ent_props.insert("double_neg_num".into(), json!("987"));

    let ir = OntologyIR {
        meta: temporal_test_meta(),
        schema,
        entities: vec![Entity {
            typed_by_source: false,
            lineage: None,
            status: None,
            retracted_reason: None,
            id: "code_1".into(),
            entity_type: "CodeItem".into(),
            properties: ent_props,
            aliases: vec![],
            provenance: vec![],
            confidence: Some(1.0),
        }],
        relations: vec![],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "Unicode patterns".into(),
            kind: "note".into(),
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![],
        held: vec![],
    };

    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);
    check_contract(&out, "rust unicode pattern constraints");

    let def = out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "CodeItem")
        .unwrap();
    let cols = def["columns"].as_array().unwrap();
    for (col, pat) in patterns {
        let c = cols
            .iter()
            .find(|c| c["name"] == col)
            .unwrap_or_else(|| panic!("missing column {col}"));
        let cs = c["constraints"].as_array().unwrap();
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0]["kind"], "pattern");
        assert_eq!(cs[0]["pattern"], pat);
        assert_eq!(cs[0]["params"]["pattern"], pat);
    }

    let (roundtrip, ws) = schema_from_aom_with_warnings(&out).unwrap();
    assert!(ws.is_empty(), "unexpected roundtrip warnings: {ws:?}");
    roundtrip.validate().unwrap();
    for (col, pat) in patterns {
        let target = format!("CodeItem.{col}");
        assert!(
            roundtrip.constraints.iter().any(|c| {
                c.kind == "pattern"
                    && c.target == target
                    && c.params.get("pattern").and_then(Value::as_str) == Some(pat)
            }),
            "pattern `{pat}` for {target} lost on roundtrip: {:?}",
            roundtrip.constraints
        );
    }

    // Invalid Unicode category (`^[a\p{X}]+$`) is rejected by OntologySchema::validate()
    // and reported as an unread constraint warning when loaded from an AOM export.
    let mut bad_schema = roundtrip.clone();
    bad_schema.constraints.push(SchemaConstraint {
        kind: "pattern".to_string(),
        target: "CodeItem.upper_code".to_string(),
        params: json!({"pattern": r"^[a\p{X}]+$"}),
    });
    assert!(
        bad_schema.validate().is_err(),
        "invalid Unicode category pattern must fail OntologySchema::validate()"
    );
    let bad_export = json!({
        "format": "auto-ontology-mcp/v1",
        "terms": [{
            "name": "CodeItem",
            "spec": {
                "table": "code_items",
                "keys": ["upper_code"],
                "columns": [{
                    "name": "upper_code",
                    "type": "text",
                    "pattern": r"^[a\p{X}]+$"
                }]
            }
        }]
    });
    let (loaded_bad, bad_ws) = schema_from_aom_with_warnings(&bad_export).unwrap();
    loaded_bad.validate().unwrap();
    assert!(
        loaded_bad.constraints.is_empty(),
        "invalid pattern constraint must not be kept: {:?}",
        loaded_bad.constraints
    );
    assert!(
        bad_ws
            .iter()
            .any(|w| w.contains("constraints not read (1)")),
        "invalid pattern must be reported as unread warning, got: {bad_ws:#?}"
    );
}

#[test]
fn lean_apply_mappings_overlaps_in_export_warns_without_creating_relation_type() {
    use ontology_engine::schema::aom::schema_from_aom_with_warnings;
    use ontology_engine::schema::ExtractionOptions;

    // Simulates an `export_ontology` document after `apply_lean_mappings` stored
    // `is_a`, `disjoint_with`, `same_as`, and `overlaps` class mappings with `proof_id`.
    let export = json!({
        "format": "auto-ontology-mcp/v1",
        "terms": [
            {"name": "Staff", "spec": {"table": "staff", "keys": ["name"],
             "columns": [{"name": "name", "type": "text"}]}},
            {"name": "Employee", "spec": {"table": "employees", "keys": ["name"],
             "columns": [{"name": "name", "type": "text"}]}},
            {"name": "Contractor", "spec": {"table": "contractors", "keys": ["name"],
             "columns": [{"name": "name", "type": "text"}]}},
            {"name": "Bot", "spec": {"table": "bots", "keys": ["name"],
             "columns": [{"name": "name", "type": "text"}]}}
        ],
        "term_relations": [
            {"source": "Employee", "relation": "is_a", "target": "Staff", "proof_id": "p1"},
            {"source": "Employee", "relation": "disjoint_with", "target": "Bot", "proof_id": "p2"},
            {"source": "Employee", "relation": "overlaps", "target": "Contractor", "proof_id": "p3"}
        ]
    });

    let (schema, ws) = schema_from_aom_with_warnings(&export).unwrap();
    schema.validate().unwrap();
    let emp = schema
        .entity_types
        .iter()
        .find(|e| e.name == "Employee")
        .unwrap();
    assert_eq!(emp.subclass_of.as_deref(), Some("Staff"));
    assert_eq!(emp.disjoint_with, ["Bot"]);
    assert!(
        !schema.relation_types.iter().any(|r| r.name == "OVERLAPS"),
        "overlaps must not become an OVERLAPS relation type: {:?}",
        schema.relation_types
    );
    assert!(
        ws.iter()
            .any(|w| w.contains("overlaps class mappings not read (1)")
                && w.contains("Employee overlaps Contractor")),
        "expected overlaps warning, got {ws:#?}"
    );

    // Same via API ExtractionOptions::parse.
    let opts = ExtractionOptions::parse(
        &json!({"schema_mode": "hybrid", "ontology_schema": export}).to_string(),
    )
    .unwrap();
    let api_schema = opts.ontology_schema.unwrap();
    assert!(!api_schema
        .relation_types
        .iter()
        .any(|r| r.name == "OVERLAPS"));
    assert!(
        opts.schema_warnings
            .iter()
            .any(|w| w.contains("overlaps class mappings not read (1)")),
        "expected API schema_warnings to include overlaps warning: {:?}",
        opts.schema_warnings
    );
}

#[test]
fn blank_glossary_and_empty_relation_targets_are_filtered_to_pass_contract() {
    use ontology_engine::ir::{
        Entity, GlossaryItem, OntologyIR, ProposedExtensions, Relation, SourceMetadata,
    };
    use ontology_engine::schema::{EntityTypeDef, PropertyDef, RelationTypeDef};
    use std::collections::BTreeMap;

    let mut props = BTreeMap::new();
    props.insert(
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
    let schema = OntologySchema {
        entity_types: vec![EntityTypeDef {
            name: "Person".to_string(),
            description: None,
            properties: props,
            keys: vec!["name".to_string()],
            synonyms: vec![],
            iri: None,
            iri_source: None,
            same_as: vec![],
            subclass_of: Some("   ".to_string()),
            disjoint_with: vec!["".to_string(), "  ".to_string()],
            partition_key: Vec::new(),
            implied_name: false,
            related_synonyms: Vec::new(),
            broad_synonyms: Vec::new(),
            narrow_synonyms: Vec::new(),
            label: None,
        }],
        relation_types: vec![RelationTypeDef {
            aliases: Vec::new(),
            roles: Default::default(),
            name: "EMPTY_TARGET".to_string(),
            description: None,
            source: "Person".to_string(),
            target: "   ".to_string(),
            properties: BTreeMap::new(),
            cardinality: None,
            iri: None,
            iri_source: None,
            same_as: vec![],
            subclass_of: None,
            disjoint_with: Vec::new(),
            key_columns: Vec::new(),
            key_name: None,
            label: None,
            separator: None,
        }],
        constraints: vec![],
        saved_queries: Vec::new(),
    };

    let mut p_props = BTreeMap::new();
    p_props.insert("name".into(), json!("Alice"));

    let ir = OntologyIR {
        meta: temporal_test_meta(),
        schema,
        entities: vec![Entity {
            typed_by_source: false,
            lineage: None,
            status: None,
            retracted_reason: None,
            id: "p1".into(),
            entity_type: "Person".into(),
            properties: p_props,
            aliases: vec![],
            provenance: vec![],
            confidence: Some(1.0),
        }],
        relations: vec![
            Relation {
                roles: Default::default(),
                id: "r1".into(),
                relation_type: "KNOWS".into(),
                source_id: "p1".into(),
                target_id: "   ".into(),
                properties: BTreeMap::new(),
                provenance: vec![],
                confidence: Some(1.0),
                lineage: None,
                status: None,
                retracted_reason: None,
            },
            Relation {
                roles: Default::default(),
                id: "r2".into(),
                relation_type: "   ".into(),
                source_id: "p1".into(),
                target_id: "p1".into(),
                properties: BTreeMap::new(),
                provenance: vec![],
                confidence: Some(1.0),
                lineage: None,
                status: None,
                retracted_reason: None,
            },
        ],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "Filter test".into(),
            kind: "note".into(),
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![
            GlossaryItem {
                name: "".into(),
                definition: "No name".into(),
            },
            GlossaryItem {
                name: "BlankDef".into(),
                definition: "   ".into(),
            },
            GlossaryItem {
                name: "  Ontology  ".into(),
                definition: "  A formal representation of domain knowledge.  ".into(),
            },
        ],
        held: vec![],
    };

    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);
    check_contract(&out, "filtered blank glossary and empty relation targets");

    let glossary = out["glossary"].as_array().unwrap();
    assert_eq!(glossary.len(), 1);
    assert_eq!(glossary[0]["name"], "Ontology");
    assert_eq!(
        glossary[0]["definition"],
        "A formal representation of domain knowledge."
    );
    let alice = out["concepts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Alice")
        .unwrap();
    assert!(
        alice["relations"].as_array().unwrap().is_empty(),
        "empty relation targets/verbs must be skipped: {}",
        alice["relations"]
    );
    let ws = warnings(&out);
    assert!(
        ws.iter().any(|w| w.contains("omitted 2 blank glossary")),
        "expected omitted glossary warning, got: {ws:#?}"
    );
}

#[test]
fn wildcard_target_relation_roundtrips_and_wildcard_source_warns() {
    use ontology_engine::ir::{OntologyIR, ProposedExtensions, SourceMetadata};
    use ontology_engine::schema::aom::schema_from_aom_with_warnings;
    use ontology_engine::schema::{EntityTypeDef, PropertyDef, RelationTypeDef};
    use std::collections::BTreeMap;

    let name_props = || {
        let mut props = BTreeMap::new();
        props.insert(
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
        props
    };

    let schema = OntologySchema {
        entity_types: vec![
            EntityTypeDef {
                name: "Person".into(),
                description: None,
                properties: name_props(),
                keys: vec!["name".into()],
                synonyms: vec![],
                iri: None,
                iri_source: None,
                same_as: vec![],
                subclass_of: None,
                disjoint_with: vec![],
                partition_key: Vec::new(),
                implied_name: false,
                related_synonyms: Vec::new(),
                broad_synonyms: Vec::new(),
                narrow_synonyms: Vec::new(),
                label: None,
            },
            EntityTypeDef {
                name: "Building".into(),
                description: None,
                properties: name_props(),
                keys: vec!["name".into()],
                synonyms: vec![],
                iri: None,
                iri_source: None,
                same_as: vec![],
                subclass_of: None,
                disjoint_with: vec![],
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
                name: "MENTIONS".into(),
                description: None,
                source: "Person".into(),
                target: "*".into(),
                properties: BTreeMap::new(),
                cardinality: None,
                iri: None,
                iri_source: None,
                same_as: vec![],
                subclass_of: None,
                disjoint_with: Vec::new(),
                key_columns: Vec::new(),
                key_name: None,
                label: None,
                separator: None,
            },
            RelationTypeDef {
                aliases: Vec::new(),
                roles: Default::default(),
                name: "locatedIn".into(),
                description: None,
                source: "*".into(),
                target: "Building".into(),
                properties: BTreeMap::new(),
                cardinality: None,
                iri: None,
                iri_source: None,
                same_as: vec![],
                subclass_of: None,
                disjoint_with: Vec::new(),
                key_columns: Vec::new(),
                key_name: None,
                label: None,
                separator: None,
            },
        ],
        constraints: vec![],
        saved_queries: Vec::new(),
    };
    schema.validate().unwrap();

    let ir = OntologyIR {
        meta: temporal_test_meta(),
        schema,
        entities: vec![],
        relations: vec![],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "Wildcard relations".into(),
            kind: "note".into(),
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![],
        held: vec![],
    };

    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);
    check_contract(&out, "wildcard relation types");

    // `source: "*"` relation type is explicitly warned in meta.warnings.
    let ws = warnings(&out);
    assert!(
        ws.iter().any(|w| {
            w.contains("wildcard-source relation types (1)")
                && w.contains("locatedIn * -> Building")
        }),
        "expected wildcard-source warning, got: {ws:#?}"
    );

    // `source: Entity -> target: "*"` relation type round-trips without warnings.
    let (roundtrip, rt_ws) = schema_from_aom_with_warnings(&out).unwrap();
    assert!(
        rt_ws.is_empty(),
        "wildcard target relation should round-trip cleanly without warnings, got: {rt_ws:#?}"
    );
    roundtrip.validate().unwrap();
    assert!(
        roundtrip
            .relation_types
            .iter()
            .any(|r| r.name == "MENTIONS" && r.source == "Person" && r.target == "*"),
        "expected Person -MENTIONS-> * to survive round-trip, got: {:?}",
        roundtrip.relation_types
    );
}

#[test]
fn empty_passages_source_fallback_uri_only_and_concept_bodies_pass_contract() {
    use ontology_engine::ir::{
        Entity, FactLineage, Modality, OntologyIR, ProposedExtensions, Provenance, SourceMetadata,
    };
    use ontology_engine::schema::{EntityTypeDef, PropertyDef};
    use std::collections::BTreeMap;

    let mut props = BTreeMap::new();
    props.insert(
        "name".to_string(),
        PropertyDef {
            prop_type: "string".into(),
            required: true,
            description: None,
            enum_values: None,
            unit: None,
            aliases: Vec::new(),
        },
    );
    let schema = OntologySchema {
        entity_types: vec![EntityTypeDef {
            name: "Organization".into(),
            description: Some("A company or group".into()),
            properties: props,
            keys: vec!["name".into()],
            synonyms: vec!["Company".into()],
            iri: Some("https://schema.org/Organization".into()),
            iri_source: None,
            same_as: vec![],
            subclass_of: None,
            disjoint_with: vec![],
            partition_key: Vec::new(),
            implied_name: false,
            related_synonyms: Vec::new(),
            broad_synonyms: Vec::new(),
            narrow_synonyms: Vec::new(),
            label: None,
        }],
        relation_types: vec![],
        constraints: vec![],
        saved_queries: Vec::new(),
    };

    let mut ent_props = BTreeMap::new();
    ent_props.insert("name".into(), json!("Acme Corp"));
    let entity = Entity {
        typed_by_source: false,
        id: "org_acme".into(),
        entity_type: "Organization".into(),
        properties: ent_props,
        aliases: vec![],
        provenance: vec![Provenance::empty(Modality::Text)],
        confidence: Some(0.95),
        lineage: Some(Box::new(FactLineage {
            accepted_by: "exact".into(),
            strategy: "grounded_v17".into(),
            models: vec!["mock".into()],
            source_blake3: "deadbeef".into(),
            derived_from: None,
        })),
        status: None,
        retracted_reason: None,
    };

    // (a) Empty passages + empty title + no uri -> fallback title = input_modality ("text").
    let ir_empty_source = OntologyIR {
        meta: temporal_test_meta(),
        schema: schema.clone(),
        entities: vec![entity.clone()],
        relations: vec![],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: String::new(),
            kind: "document".into(),
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![],
        held: vec![],
    };
    let out_fallback = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir_empty_source);
    assert_eq!(out_fallback["passages"].as_array().unwrap().len(), 0);
    assert_eq!(out_fallback["source"]["title"], "text");
    assert!(out_fallback["source"].get("uri").is_none());
    check_contract(&out_fallback, "empty passages with blank source.title");

    // (b) Empty title + non-empty uri -> uri preserved, title not overwritten, passes contract.
    let ir_uri_only = OntologyIR {
        source: SourceMetadata {
            title: String::new(),
            kind: "document".into(),
            uri: Some("https://docs.example.com/acme".into()),
            ..Default::default()
        },
        ..ir_empty_source.clone()
    };
    let out_uri_only = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir_uri_only);
    assert_eq!(
        out_uri_only["source"]["uri"],
        "https://docs.example.com/acme"
    );
    assert_eq!(out_uri_only["source"]["title"], "");
    check_contract(&out_uri_only, "URI-only source with empty title");

    // (c) `concepts[].body` carries `## Ontology` on type concepts and `## Overview` / `## Lineage`
    // on entity concepts, and passes contract 1.3 schema.
    let concepts = out_fallback["concepts"].as_array().unwrap();
    let type_concept = concepts
        .iter()
        .find(|c| c["name"] == "Organization")
        .expect("type concept Organization present");
    let type_body = type_concept["body"]
        .as_str()
        .expect("type concept has body");
    assert!(
        type_body.contains("## Ontology"),
        "expected ## Ontology in type concept body, got: {type_body}"
    );
    let entity_concept = concepts
        .iter()
        .find(|c| c["name"] == "Acme Corp")
        .expect("entity concept Acme Corp present");
    let entity_body = entity_concept["body"]
        .as_str()
        .expect("entity concept has body");
    assert!(
        entity_body.contains("## Overview") && entity_body.contains("## Lineage"),
        "expected ## Overview and ## Lineage in entity concept body, got: {entity_body}"
    );
}

#[test]
fn on_conflict_policies_and_create_missing_refs_pass_aom_schemas() {
    use ontology_engine::ir::{
        Entity, Modality, OntologyIR, ProposedExtensions, Provenance, SourceMetadata,
    };
    use ontology_engine::schema::{AomOnConflict, EntityTypeDef, PropertyDef};
    use ontology_engine::serializer::auto_ontology_mcp::{
        serialize_with_options, AomSerializeOptions,
    };
    use std::collections::BTreeMap;

    let mut props = BTreeMap::new();
    props.insert(
        "name".to_string(),
        PropertyDef {
            prop_type: "string".into(),
            required: true,
            description: None,
            enum_values: None,
            unit: None,
            aliases: Vec::new(),
        },
    );
    let schema = OntologySchema {
        entity_types: vec![EntityTypeDef {
            name: "Person".into(),
            description: None,
            properties: props,
            keys: vec!["name".into()],
            synonyms: vec![],
            iri: None,
            iri_source: None,
            same_as: vec![],
            subclass_of: None,
            disjoint_with: vec![],
            partition_key: Vec::new(),
            implied_name: false,
            related_synonyms: Vec::new(),
            broad_synonyms: Vec::new(),
            narrow_synonyms: Vec::new(),
            label: None,
        }],
        relation_types: vec![],
        constraints: vec![],
        saved_queries: Vec::new(),
    };
    let mut ent_props = BTreeMap::new();
    ent_props.insert("name".into(), json!("Alice"));
    let ir = OntologyIR {
        meta: temporal_test_meta(),
        schema,
        // A superseded version of Alice first, as a source states it.
        entities: vec![
            Entity {
                typed_by_source: false,
                id: "p_alice_old".into(),
                entity_type: "Person".into(),
                properties: ent_props.clone(),
                aliases: vec![],
                provenance: vec![Provenance::empty(Modality::Text)],
                confidence: Some(0.9),
                lineage: None,
                status: Some(ontology_engine::ir::FactStatus::Superseded),
                retracted_reason: None,
            },
            Entity {
                typed_by_source: false,
                id: "p_alice".into(),
                entity_type: "Person".into(),
                properties: ent_props,
                aliases: vec![],
                provenance: vec![Provenance::empty(Modality::Text)],
                confidence: Some(0.9),
                lineage: None,
                status: None,
                retracted_reason: None,
            },
        ],
        relations: vec![],
        proposed_extensions: ProposedExtensions::default(),
        source: SourceMetadata {
            title: "Conflict policy test".into(),
            kind: "note".into(),
            ..Default::default()
        },
        passages: vec![],
        glossary: vec![],
        held: vec![],
    };

    for policy in [
        AomOnConflict::Update,
        AomOnConflict::Skip,
        AomOnConflict::Error,
        AomOnConflict::Flag,
    ] {
        for create_missing_refs in [true, false] {
            let out = serialize_with_options(
                &ir,
                AomSerializeOptions {
                    on_conflict: policy,
                    create_missing_refs,
                },
            );
            let ctx = format!(
                "on_conflict={} create_missing_refs={create_missing_refs}",
                policy.as_str()
            );
            check_contract(&out, &ctx);
            let batch = &out["records"][0];
            assert_eq!(batch["on_conflict"], policy.as_str(), "{ctx}");
            assert_eq!(batch["create_missing_refs"], create_missing_refs, "{ctx}");
            // Every mode sends the superseded version as its own row after the current
            // one: the store never matches a retired `_status` to the current row.
            let rows = batch["records"].as_array().unwrap();
            assert_eq!(rows.len(), 2, "{ctx}");
            assert!(rows[0].get("_status").is_none(), "{ctx}");
            assert_eq!(rows[1]["_status"], "superseded", "{ctx}");
            assert_eq!(
                rows[1]["_superseded_by"],
                json!({"keys": {"name": "Alice"}}),
                "{ctx}"
            );
            assert!(warnings(&out).iter().all(|w| !w.contains("_note")), "{ctx}");
        }
    }
}

/// `--known-entities` reads auto-ontology-mcp's `export_ontology(known_entities=true)`;
/// since AOM-231 it can also carry `records=true`, and retired rows go to
/// `retired_entities` (see tests/known_entities.rs).
#[test]
fn export_ontology_options_match_auto_ontology_mcp() {
    let s = tool_schemas();
    let props = &s["export_ontology"]["properties"];
    for opt in ["known_entities", "records"] {
        assert_eq!(props[opt]["type"], "boolean", "{opt}");
        assert_eq!(props[opt]["default"], false, "{opt}");
    }
    assert!(props["known_entities"]["description"]
        .as_str()
        .unwrap()
        .contains("retired_entities"));
    assert!(props["records"]["description"]
        .as_str()
        .unwrap()
        .contains("_superseded_by"));
}

/// Contract 1.6 (auto-ontology-mcp AOM-239): an Obsidian note read without a model passes
/// every tool schema, its links are `links_to` relations, its sections are passages with
/// `line N` / `lines A-B` locators, and a note inside the vault names its vault path as
/// `source.original` (kind `note`), so `index_vault` reports it as already modeled.
#[test]
fn an_obsidian_note_is_a_note_source_with_its_vault_path() {
    assert_eq!(CONTRACT_VERSION, "1.6");
    let vault = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/obsidian");
    let note = vault.join("Alpha.md");
    let with = json_of(&[
        note.to_str().unwrap(),
        "--offline",
        "-f",
        "auto_ontology_mcp",
        "--vault-root",
        vault.to_str().unwrap(),
    ]);
    check_contract(&with, "Alpha.md in the vault");
    assert_eq!(with["meta"]["contract_version"], "1.6");
    assert_eq!(with["source"]["original"], "Alpha.md");
    assert_eq!(with["source"]["kind"], "note");
    let passages = with["passages"].as_array().unwrap();
    assert!(!passages.is_empty());
    for p in passages {
        let loc = p["locator"].as_str().unwrap();
        assert!(
            loc.starts_with("line ") || loc.starts_with("lines "),
            "AOM locator: {loc}"
        );
        assert_eq!(p["terms"], json!(["Alpha"]));
    }
    let alpha = with["concepts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Alpha")
        .expect("the note's Term");
    let targets: HashSet<&str> = alpha["relations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["relation"] == "links_to")
        .map(|r| r["target"].as_str().unwrap())
        .collect();
    assert_eq!(targets, HashSet::from(["Beta", "Gamma", "Spec"]));
    assert_eq!(
        alpha["synonyms"],
        json!(["Project Alpha", "PA"]),
        "frontmatter aliases are synonyms"
    );

    let without = json_of(&[
        note.to_str().unwrap(),
        "--offline",
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&without, "Alpha.md alone");
    assert!(without["source"].get("original").is_none());
    assert_eq!(without["meta"]["contract_version"], "1.6");
}

/// Auto Ontology MCP v0.9.0 (AOM-278) truncates `search_text` passage hits above 600
/// characters and reopens the full stored passage through `get_source(source, passage_ref)`.
/// `ontology-anything` must emit the complete verbatim section text (up to
/// `MAX_PASSAGE_CHARS` = 5,000), heading and `lines A-B` locator without cutting at 600
/// characters, and the emitted `passages` must pass `save_passages` in `tool_schemas.json`.
#[test]
fn markdown_passage_over_600_chars_keeps_full_text_heading_and_line_range() {
    let dir = tempfile::tempdir().unwrap();
    let note = dir.path().join("Manual.md");
    let expected_long = "\
Step 1: verify the primary telemetry feed in [[Runbook]] before paging the on-call engineer.\n\
Step 2: capture the failing request identifier, timestamp, payload digest, and retry counter.\n\
Step 3: compare the recorded schema fingerprint against the active store snapshot first.\n\
Step 4: isolate the affected queue partition and pause background replay jobs safely.\n\
Step 5: record the incident timeline, affected endpoints, and customer impact summary.\n\
Step 6: inspect cross-region replication lag and verify every pending frame stays intact.\n\
Step 7: confirm recovery across three consecutive health probes before closing the ticket.\n\
Step 8: archive the signed diagnostic bundle and attach the post-incident audit reference.";
    let char_count = expected_long.chars().count();
    assert!(
        char_count > 600 && char_count < 5000,
        "expected passage length in (600, 5000), got {char_count}"
    );
    let markdown = format!(
        "---\ntitle: Operations Manual\n---\n\n## Overview\nShort summary by Naru Sol linking to [[Runbook]].\n\n## Escalation Procedure\n{expected_long}\n"
    );
    std::fs::write(&note, markdown).unwrap();

    let out = json_of(&[
        note.to_str().unwrap(),
        "--offline",
        "-f",
        "auto_ontology_mcp",
        "--source-uri",
        "https://wiki.example.com/manual",
    ]);
    check_contract(&out, "Manual.md with >600-char passage");
    assert_valid(
        "save_passages",
        &json!({"passages": out["passages"], "source": out["source"]}),
        &tool_schemas(),
    );

    let passages = out["passages"].as_array().unwrap();
    assert_eq!(passages.len(), 2, "{passages:#?}");
    assert_eq!(passages[0]["heading"], "Overview");
    assert_eq!(passages[0]["locator"], "line 6");
    assert_eq!(
        passages[0]["text"],
        "Short summary by Naru Sol linking to [[Runbook]]."
    );

    let long = &passages[1];
    assert_eq!(long["kind"], "quote");
    assert_eq!(long["heading"], "Escalation Procedure");
    assert_eq!(long["locator"], "lines 9-16");
    assert_eq!(long["text"], expected_long);
    assert!(!long["text"].as_str().unwrap().ends_with('…'));
    assert_eq!(long["terms"], json!(["Manual"]));
}

/// `add_records` has no field for who typed a record (`property_graph`'s `by`, for Meta
/// Ontology Lean's MOL-132): records a model typed still fit the store's tool schema, carry
/// no `by` column the store would refuse, and the loss report counts them. Records the
/// source typed lose nothing.
#[test]
fn who_typed_a_record_is_reported_lost_and_never_sent() {
    use ontology_engine::ir::OntologyIR;
    use ontology_engine::schema::OutputFormat;
    use ontology_engine::serializer::loss_report::serialize_with_loss_report;

    let ir = |model: &str, check: &str| -> OntologyIR {
        let entity = |id: &str, name: &str| {
            json!({"id": id, "type": "Person", "properties": {"name": name},
                   "provenance": [{"modality": "text", "evidence": name, "verified": true}],
                   "lineage": {"source_blake3": "h", "strategy": "s", "models": [model],
                               "accepted_by": check}})
        };
        serde_json::from_value(json!({
            "meta": {"input_modality": "text", "schema_mode": "strict", "extraction_strategy": "s",
                     "cache_hit": false, "provider": "p", "model_used": model, "elapsed_ms": 0},
            "schema": {"entity_types": [{"name": "Person", "keys": ["name"],
                                         "properties": {"name": {"type": "string"}}}],
                       "relation_types": []},
            "entities": [entity("a", "Mina Park"), entity("b", "Ben Cho")],
            "relations": []
        }))
        .unwrap()
    };
    let lost = |ir: &OntologyIR| {
        let (out, report) = serialize_with_loss_report(ir, OutputFormat::AutoOntologyMcp, None);
        check_contract(&out, "who typed a record");
        for batch in out["records"].as_array().unwrap() {
            for row in batch["records"].as_array().unwrap() {
                assert!(row.get("by").is_none(), "{row}");
            }
        }
        report
            .losses
            .iter()
            .find(|l| l.feature == "entity_typed_by")
            .map(|l| l.count)
    };
    assert_eq!(lost(&ir("gpt", "exact_quote_verifier")), Some(2));
    assert_eq!(lost(&ir("deterministic", "symbolic_parser")), None);
}

/// Auto Ontology MCP AOM-281 (`_discover_cross_source_joins` and cross-source `Validator` over
/// `_VirtualCatalog`): offline `auto_ontology_mcp` extraction preserves snake_case table and
/// column identifiers (never leading `_`), declared natural keys (`keys` and column `key: true`),
/// exact column types (`text`, `integer`, `number`), and `add_records` ordering where current
/// rows precede superseded and retracted rows (`_status`, `_retracted_reason`,
/// `_superseded_by: {"keys": ...}`), with every emitted object passing `tool_schemas.json`.
#[test]
fn cross_source_join_keys_types_and_retired_rows_match_aom_281_contract() {
    let dir = tempfile::tempdir().unwrap();
    let schema_path = dir.path().join("regional_contracts.yaml");
    std::fs::write(
        &schema_path,
        "\
entity_types:
  - name: RegionalContract
    description: Regional billing contract joined across datasources by contract_code
    keys: [contract_code]
    properties:
      contract_code: {type: string, required: true}
      seat_count: {type: integer, required: true}
      amount_usd: {type: number, required: true}
      valid_from: {type: date}
      valid_until: {type: date}
relation_types: []
",
    )
    .unwrap();

    // 1) Offline deterministic table extraction with temporal supersession (`valid_until` -> `valid_from`).
    let csv_path = dir.path().join("regional_contracts.csv");
    std::fs::write(
        &csv_path,
        "\
contract_code,seat_count,amount_usd,valid_from,valid_until
C7,10,100.5,2026-01-01,2026-02-10
C7,12,120.75,2026-02-10,
C8,5,80.25,2026-01-15,
",
    )
    .unwrap();

    let csv_out = json_of(&[
        csv_path.to_str().unwrap(),
        "--offline",
        "-m",
        "strict",
        "--schema",
        schema_path.to_str().unwrap(),
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&csv_out, "AOM-281 cross-source CSV contract");

    let assert_entity_def = |out: &Value, ctx: &str| {
        let entities = out["entities"].as_array().unwrap();
        assert_eq!(entities.len(), 1, "{ctx}: {entities:#?}");
        let def = &entities[0];
        assert_eq!(def["name"], "RegionalContract", "{ctx}");
        let table = def["table"].as_str().unwrap();
        assert_eq!(table, "regional_contracts", "{ctx}");
        assert!(
            is_ident(table, 63) && !table.starts_with('_'),
            "{ctx}: {table}"
        );
        assert_eq!(def["keys"], json!(["contract_code"]), "{ctx}");

        let cols = def["columns"].as_array().unwrap();
        let mut by_col = std::collections::HashMap::new();
        for col in cols {
            let cname = col["name"].as_str().unwrap();
            assert!(
                is_ident(cname, 63) && !cname.starts_with('_') && cname != "id",
                "{ctx}: column {cname}"
            );
            by_col.insert(cname, col);
        }
        assert_eq!(by_col["contract_code"]["type"], "text", "{ctx}");
        assert_eq!(by_col["contract_code"]["key"], json!(true), "{ctx}");
        assert_eq!(by_col["contract_code"]["required"], json!(true), "{ctx}");
        assert_eq!(by_col["seat_count"]["type"], "integer", "{ctx}");
        assert!(by_col["seat_count"].get("key").is_none(), "{ctx}");
        assert_eq!(by_col["amount_usd"]["type"], "number", "{ctx}");
        assert!(by_col["amount_usd"].get("key").is_none(), "{ctx}");
    };
    assert_entity_def(&csv_out, "CSV define_entity");

    let csv_rows = csv_out["records"][0]["records"].as_array().unwrap();
    assert_eq!(csv_rows.len(), 3, "{csv_rows:#?}");
    assert!(csv_rows[0].get("_status").is_none(), "{csv_rows:#?}");
    assert!(csv_rows[1].get("_status").is_none(), "{csv_rows:#?}");
    let current_codes: HashSet<&str> = csv_rows[..2]
        .iter()
        .map(|r| r["contract_code"].as_str().unwrap())
        .collect();
    assert_eq!(current_codes, HashSet::from(["C7", "C8"]));
    let c7_current = csv_rows[..2]
        .iter()
        .find(|r| r["contract_code"] == "C7")
        .unwrap();
    assert_eq!(c7_current["seat_count"], json!(12));
    assert_eq!(c7_current["amount_usd"], json!(120.75));
    assert_eq!(csv_rows[2]["contract_code"], "C7");
    assert_eq!(csv_rows[2]["seat_count"], json!(10));
    assert_eq!(csv_rows[2]["amount_usd"], json!(100.5));
    assert_eq!(csv_rows[2]["_status"], "superseded");
    assert_eq!(
        csv_rows[2]["_superseded_by"],
        json!({"keys": {"contract_code": "C7"}})
    );

    // 2) Offline extraction with both superseded and retracted rows via local plugin strategy.
    let ledger_path = dir.path().join("ledger.txt");
    std::fs::write(
        &ledger_path,
        "Contract C7 initially billed 10 seats at 100.5, withdrawn draft C7 9 seats at 95.0, \
         corrected to C7 12 seats at 120.75. Contract C8 for 5 seats at 80.25 was retracted as duplicate.",
    )
    .unwrap();
    let plugin_path = dir.path().join("retired_contracts_plugin.py");
    std::fs::write(
        &plugin_path,
        r#"import json, sys
req = json.load(sys.stdin)
chunk = req["chunks"][0]
cid = chunk["chunk_id"]
def prov(quote):
    idx = chunk["text"].index(quote)
    return [{"modality": "text", "chunk_id": cid, "char_start": idx, "char_end": idx + len(quote), "evidence": quote}]
entities = [
    {
        "id": "c7_sup",
        "type": "RegionalContract",
        "properties": {"contract_code": "C7", "seat_count": 10, "amount_usd": 100.5},
        "status": "superseded",
        "provenance": prov("C7 initially billed 10 seats at 100.5"),
    },
    {
        "id": "c7_ret",
        "type": "RegionalContract",
        "properties": {"contract_code": "C7", "seat_count": 9, "amount_usd": 95.0},
        "status": "retracted",
        "retracted_reason": "withdrawn draft",
        "provenance": prov("withdrawn draft C7 9 seats at 95.0"),
    },
    {
        "id": "c7_cur",
        "type": "RegionalContract",
        "properties": {"contract_code": "C7", "seat_count": 12, "amount_usd": 120.75},
        "provenance": prov("C7 12 seats at 120.75"),
    },
    {
        "id": "c8_ret",
        "type": "RegionalContract",
        "properties": {"contract_code": "C8", "seat_count": 5, "amount_usd": 80.25},
        "status": "retracted",
        "retracted_reason": "duplicate filing",
        "provenance": prov("Contract C8 for 5 seats at 80.25 was retracted"),
    },
]
json.dump({"entities": entities, "relations": []}, sys.stdout)
"#,
    )
    .unwrap();

    let plugin_out = json_of(&[
        ledger_path.to_str().unwrap(),
        "--offline",
        "-m",
        "strict",
        "--schema",
        schema_path.to_str().unwrap(),
        "--strategy",
        plugin_path.to_str().unwrap(),
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&plugin_out, "AOM-281 cross-source retired rows contract");
    assert_entity_def(&plugin_out, "plugin define_entity");

    let rows = plugin_out["records"][0]["records"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{rows:#?}");
    // Current row comes first; all retired rows (`superseded` and `retracted`) follow.
    assert_eq!(rows[0]["contract_code"], "C7");
    assert_eq!(rows[0]["seat_count"], json!(12));
    assert_eq!(rows[0]["amount_usd"], json!(120.75));
    assert!(rows[0].get("_status").is_none(), "{rows:#?}");

    assert_eq!(rows[1]["_status"], "superseded");
    assert_eq!(rows[1]["amount_usd"], json!(100.5));
    assert_eq!(
        rows[1]["_superseded_by"],
        json!({"keys": {"contract_code": "C7"}})
    );

    assert_eq!(rows[2]["_status"], "retracted");
    assert_eq!(rows[2]["amount_usd"], json!(95.0));
    assert_eq!(rows[2]["_retracted_reason"], "withdrawn draft");
    assert_eq!(
        rows[2]["_superseded_by"],
        json!({"keys": {"contract_code": "C7"}})
    );

    assert_eq!(rows[3]["contract_code"], "C8");
    assert_eq!(rows[3]["_status"], "retracted");
    assert_eq!(rows[3]["_retracted_reason"], "duplicate filing");
    assert!(rows[3].get("_superseded_by").is_none(), "{rows:#?}");
}

/// Auto Ontology MCP AOM-290 (`pitfalls._forms`) pluralization parity and undeclared
/// ISO `date` / `datetime` column inference: `define_entity.table` agrees with
/// `property_graph` `schema.entity_types[].auto_ontology_mcp.table`, and undeclared
/// properties observed on records infer `"date"` only for valid 10-char ISO calendar
/// dates, `"datetime"` for valid ISO timestamps (or mixed date + datetime), and `"text"`
/// for bare years, year-months, plain strings, or mixed types.
#[test]
fn table_pluralization_and_undeclared_temporal_columns_match_aom_290_contract() {
    let dir = tempfile::tempdir().unwrap();
    let schema_path = dir.path().join("plural_and_temporal.yaml");
    std::fs::write(
        &schema_path,
        "\
entity_types:
  - {name: Branch, keys: [name], properties: {branch_code: {type: string}, name: {type: string, required: true}}}
  - {name: Box, keys: [name], properties: {name: {type: string}}}
  - {name: Dish, keys: [name], properties: {name: {type: string}}}
  - {name: Address, keys: [name], properties: {name: {type: string}}}
  - {name: Class, keys: [name], properties: {name: {type: string}}}
  - {name: Repairs, keys: [name], properties: {name: {type: string}}}
  - {name: Orders, keys: [name], properties: {name: {type: string}}}
  - {name: Company, keys: [name], properties: {name: {type: string}}}
  - {name: Copy, keys: [name], properties: {name: {type: string}}}
  - {name: Survey, keys: [name], properties: {name: {type: string}}}
  - {name: Deploy, keys: [name], properties: {name: {type: string}}}
  - {name: Guy, keys: [name], properties: {name: {type: string}}}
relation_types: []
",
    )
    .unwrap();

    // Hybrid extraction on Branch CSV with declared `branch_code` + `name` plus undeclared temporal/text columns.
    let csv_path = dir.path().join("branches.csv");
    std::fs::write(
        &csv_path,
        "\
branch_code,name,curator,opened_on,audited_at,last_event,founded_year,review_month,mixed_note
BR-1,Central,Naru Sol,2024-02-29,2026-03-01T09:30:00Z,2026-03-01,2026,2026-03,2026-03-01
BR-2,Harbor,Naru Song,2026-05-12,2026-05-12 14:45:00,2026-05-12T18:00:00+09:00,2025,2026-05,pending
BR-3,Annex,Naru Sol,,,,,,
",
    )
    .unwrap();

    let aom = json_of(&[
        csv_path.to_str().unwrap(),
        "--offline",
        "-m",
        "hybrid",
        "--schema",
        schema_path.to_str().unwrap(),
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(
        &aom,
        "AOM-290 pluralization and undeclared temporal columns",
    );

    let pg = json_of(&[
        csv_path.to_str().unwrap(),
        "--offline",
        "-m",
        "hybrid",
        "--schema",
        schema_path.to_str().unwrap(),
        "-f",
        "property_graph",
    ]);

    let expected_tables = [
        ("Branch", "branches"),
        ("Box", "boxes"),
        ("Dish", "dishes"),
        ("Address", "addresses"),
        ("Class", "classes"),
        ("Repairs", "repairs"),
        ("Orders", "orders"),
        ("Company", "companies"),
        ("Copy", "copies"),
        ("Survey", "surveys"),
        ("Deploy", "deploys"),
        ("Guy", "guys"),
    ];
    for (entity_name, want_table) in expected_tables {
        let aom_def = aom["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == entity_name)
            .unwrap_or_else(|| panic!("missing define_entity for {entity_name}"));
        assert_eq!(aom_def["table"], want_table, "{entity_name}");
        let pg_def = pg["schema"]["entity_types"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == entity_name)
            .unwrap_or_else(|| panic!("missing property_graph type for {entity_name}"));
        assert_eq!(
            pg_def["auto_ontology_mcp"]["table"], want_table,
            "property_graph store_names mismatch for {entity_name}"
        );
    }

    let branch_def = aom["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "Branch")
        .unwrap();
    let col_types: std::collections::HashMap<&str, &str> = branch_def["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["name"].as_str().unwrap(), c["type"].as_str().unwrap()))
        .collect();
    assert_eq!(col_types.get("name"), Some(&"text"), "{col_types:?}");
    assert_eq!(col_types.get("curator"), Some(&"text"), "{col_types:?}");
    assert_eq!(col_types.get("opened_on"), Some(&"date"), "{col_types:?}");
    assert_eq!(
        col_types.get("audited_at"),
        Some(&"datetime"),
        "{col_types:?}"
    );
    assert_eq!(
        col_types.get("last_event"),
        Some(&"datetime"),
        "{col_types:?}"
    );
    assert_eq!(
        col_types.get("founded_year"),
        Some(&"text"),
        "{col_types:?}"
    );
    assert_eq!(
        col_types.get("review_month"),
        Some(&"text"),
        "{col_types:?}"
    );
    assert_eq!(col_types.get("mixed_note"), Some(&"text"), "{col_types:?}");
}

/// Converts an `auto_ontology_mcp` bundle (`entities`, `concepts`) into an equivalent
/// `export_ontology` (`auto-ontology-mcp/v1`) document (`terms` with `spec` and
/// `term_relations`), so III->I re-extraction is verified against both schema shapes.
fn aom_bundle_to_export_ontology(aom: &Value) -> Value {
    let terms: Vec<Value> = aom["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let mut spec = json!({
                "table": e["table"],
                "keys": e.get("keys").cloned().unwrap_or_else(|| json!([])),
                "columns": e["columns"],
            });
            if let Some(ont) = e.get("ontology") {
                spec["ontology"] = ont.clone();
            }
            json!({
                "name": e["name"],
                "table": e["table"],
                "status": "draft",
                "description": e.get("description").cloned().unwrap_or(Value::Null),
                "synonyms": e.get("synonyms").cloned().unwrap_or_else(|| json!([])),
                "columns": [],
                "sql_attributes": [],
                "spec": spec,
            })
        })
        .collect();

    let mut term_relations: Vec<Value> = Vec::new();
    for c in aom["concepts"].as_array().into_iter().flatten() {
        let Some(src) = c.get("name").and_then(Value::as_str) else {
            continue;
        };
        for r in c["relations"].as_array().into_iter().flatten() {
            let mut tr = json!({
                "source": src,
                "relation": r["relation"],
                "target": r["target"],
            });
            if let Some(desc) = r.get("description") {
                tr["description"] = desc.clone();
            }
            term_relations.push(tr);
        }
    }

    json!({
        "format": "auto-ontology-mcp/v1",
        "terms": terms,
        "term_relations": term_relations,
        "relationships": [],
    })
}

/// Mirrors Meta Ontology Lean MOL-166 `scripts/trilogy_store.py::compare`: verifies that
/// entity-type, relation-type and relation counts do not shrink, every
/// `schema.relation_types` `(name, source, target)` triple is preserved, and every
/// extracted relation's `(type, (source_type, source_keys), (target_type, target_keys))`
/// multiset entry is preserved.
fn assert_mol166_iii_to_i_preserved(before: &Value, after: &Value, ctx: &str) {
    use std::collections::{BTreeMap, BTreeSet};

    type RelTypeKey = (String, String, String);
    type EntKey = (String, Vec<(String, String)>);
    type RelInstKey = (String, EntKey, EntKey);

    let snapshot = |doc: &Value, side: &str| {
        let ets = doc["schema"]["entity_types"].as_array().unwrap();
        let rts_raw = doc["schema"]["relation_types"].as_array().unwrap();
        let rels_raw = doc["relations"].as_array().unwrap();
        let counts = (ets.len(), rts_raw.len(), rels_raw.len());

        let rts: BTreeSet<RelTypeKey> = rts_raw
            .iter()
            .map(|rt| {
                (
                    rt["name"].as_str().unwrap().to_string(),
                    rt["source"].as_str().unwrap().to_string(),
                    rt["target"].as_str().unwrap().to_string(),
                )
            })
            .collect();

        let mut type_keys: std::collections::HashMap<String, Vec<String>> = Default::default();
        for et in ets {
            let ks: Vec<String> = et["keys"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            type_keys.insert(et["name"].as_str().unwrap().to_string(), ks);
        }

        let mut ents: std::collections::HashMap<String, EntKey> = Default::default();
        for e in doc["entities"].as_array().unwrap() {
            let etype = e["type"].as_str().unwrap().to_string();
            let props = e["properties"].as_object();
            let kv: Vec<(String, String)> = match type_keys.get(&etype) {
                Some(ks) if !ks.is_empty() => ks
                    .iter()
                    .map(|k| {
                        let v = props.and_then(|m| m.get(k)).unwrap_or(&Value::Null);
                        (k.clone(), serde_json::to_string(v).unwrap())
                    })
                    .collect(),
                _ => match props {
                    Some(m) if !m.is_empty() => m
                        .iter()
                        .map(|(k, v)| (k.clone(), serde_json::to_string(v).unwrap()))
                        .collect(),
                    _ => vec![("_id".to_string(), serde_json::to_string(&e["id"]).unwrap())],
                },
            };
            ents.insert(e["id"].as_str().unwrap().to_string(), (etype, kv));
        }

        let mut rels: BTreeMap<RelInstKey, usize> = BTreeMap::new();
        for r in rels_raw {
            let sid = r["source_id"].as_str().unwrap();
            let tid = r["target_id"].as_str().unwrap();
            let src = ents.get(sid).cloned().unwrap_or_else(|| {
                (
                    format!("<missing-{side}>"),
                    vec![("_id".into(), sid.into())],
                )
            });
            let tgt = ents.get(tid).cloned().unwrap_or_else(|| {
                (
                    format!("<missing-{side}>"),
                    vec![("_id".into(), tid.into())],
                )
            });
            let key = (r["type"].as_str().unwrap().to_string(), src, tgt);
            *rels.entry(key).or_insert(0) += 1;
        }
        (counts, rts, rels)
    };

    let (b_cnt, b_rts, b_rels) = snapshot(before, "before");
    let (a_cnt, a_rts, a_rels) = snapshot(after, "after");
    assert!(
        a_cnt.0 >= b_cnt.0 && a_cnt.1 >= b_cnt.1 && a_cnt.2 >= b_cnt.2,
        "{ctx}: counts shrank from {b_cnt:?} to {a_cnt:?}"
    );
    let miss_rts: Vec<_> = b_rts.difference(&a_rts).collect();
    assert!(
        miss_rts.is_empty(),
        "{ctx}: missing relation_types {miss_rts:?} (after: {a_rts:?})"
    );
    for (rel_key, &want_n) in &b_rels {
        let got_n = a_rels.get(rel_key).copied().unwrap_or(0);
        assert!(
            got_n >= want_n,
            "{ctx}: relation {rel_key:?} occurred {want_n} times before, {got_n} times after\nafter rels: {a_rels:#?}"
        );
    }
}

/// Meta Ontology Lean MOL-166 (`scripts/trilogy_store.py::compare` III->I):
/// 1. Schema-less extraction of `examples/team.csv` (8 relations) and a multi-table folder
///    (9 relations) preserves every `(name, source, target)` relation type, every relation's
///    endpoint entity types and key values, and row scalar properties when re-extracted with
///    `--schema` set to either `auto_ontology_mcp` or `export_ontology`.
/// 2. Multiple entity types (`Hold`, `Loan`) declaring `member: ref:Member` and `copy: ref:Copy`
///    disambiguate duplicate relation names by source (`MEMBER_LOAN`, `COPY_LOAN` instead of
///    `MEMBER_MEMBER`, `COPY_COPY`) and preserve all 18 relations across III->I re-extraction.
#[test]
fn mol166_iii_to_i_preserves_induced_and_ref_relations() {
    let dir = tempfile::tempdir().unwrap();

    // 1a. Single-table schema-less induction (`examples/team.csv`: 8 relations -> 8).
    let team_before = json_of(&["examples/team.csv", "--offline", "-f", "property_graph"]);
    assert_eq!(team_before["relations"].as_array().unwrap().len(), 8);
    let team_aom = json_of(&["examples/team.csv", "--offline", "-f", "auto_ontology_mcp"]);
    check_contract(&team_aom, "MOL-166 team.csv auto_ontology_mcp");
    let team_aom_path = dir.path().join("team_aom.json");
    std::fs::write(
        &team_aom_path,
        serde_json::to_string_pretty(&team_aom).unwrap(),
    )
    .unwrap();
    let team_export_path = dir.path().join("team_export.json");
    std::fs::write(
        &team_export_path,
        serde_json::to_string_pretty(&aom_bundle_to_export_ontology(&team_aom)).unwrap(),
    )
    .unwrap();

    for (kind, schema_path) in [
        ("auto_ontology_mcp", &team_aom_path),
        ("export_ontology", &team_export_path),
    ] {
        let team_after = json_of(&[
            "examples/team.csv",
            "--offline",
            "--schema",
            schema_path.to_str().unwrap(),
            "-f",
            "property_graph",
        ]);
        assert_eq!(
            team_after["relations"].as_array().unwrap().len(),
            8,
            "team.csv ({kind})"
        );
        assert_mol166_iii_to_i_preserved(&team_before, &team_after, &format!("team.csv ({kind})"));
        let naru = team_after["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["type"] == "Person" && e["properties"]["name"] == "Naru Sol")
            .expect("Naru Sol Person entity");
        assert_eq!(naru["properties"]["role"], "Product Designer");
        assert_eq!(naru["properties"]["project"], "Review Console");
        assert_eq!(naru["properties"]["language"], "TypeScript");
        assert_eq!(naru["properties"]["organization"], "Developer Experience");
    }

    // 1b. Multi-table folder schema-less induction (9 relations -> 9).
    let folder = dir.path().join("workspace");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("departments.csv"),
        "name,city,floor\nEngineering,Seoul,3\nResearch,Seoul,5\nDesign,Busan,2\n",
    )
    .unwrap();
    std::fs::write(
        folder.join("projects.csv"),
        "name,language,department\nOntology Engine,Rust,Engineering\nEvidence Verifier,Rust,Research\nReview Console,TypeScript,Design\n",
    )
    .unwrap();
    let folder_before = json_of(&[
        folder.to_str().unwrap(),
        "--merge",
        "--offline",
        "-f",
        "property_graph",
    ]);
    assert_eq!(folder_before["relations"].as_array().unwrap().len(), 9);
    let folder_aom = json_of(&[
        folder.to_str().unwrap(),
        "--merge",
        "--offline",
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&folder_aom, "MOL-166 multi-table folder auto_ontology_mcp");
    let folder_aom_path = dir.path().join("folder_aom.json");
    std::fs::write(
        &folder_aom_path,
        serde_json::to_string_pretty(&folder_aom).unwrap(),
    )
    .unwrap();
    let folder_export_path = dir.path().join("folder_export.json");
    std::fs::write(
        &folder_export_path,
        serde_json::to_string_pretty(&aom_bundle_to_export_ontology(&folder_aom)).unwrap(),
    )
    .unwrap();

    for (kind, schema_path) in [
        ("auto_ontology_mcp", &folder_aom_path),
        ("export_ontology", &folder_export_path),
    ] {
        let folder_after = json_of(&[
            folder.to_str().unwrap(),
            "--merge",
            "--offline",
            "--schema",
            schema_path.to_str().unwrap(),
            "-f",
            "property_graph",
        ]);
        assert_eq!(
            folder_after["relations"].as_array().unwrap().len(),
            9,
            "folder ({kind})"
        );
        assert_mol166_iii_to_i_preserved(
            &folder_before,
            &folder_after,
            &format!("multi-table folder ({kind})"),
        );
    }

    // 2. Duplicate ref columns (`Hold` and `Loan` both having `member: ref:Member` and
    //    `copy: ref:Copy`): source-based relation names (`MEMBER_LOAN`, `COPY_LOAN`) and
    //    full 18-relation preservation across III->I re-extraction.
    let lib_dir = dir.path().join("library");
    std::fs::create_dir_all(&lib_dir).unwrap();
    let lib_yaml = dir.path().join("library.yaml");
    std::fs::write(
        &lib_yaml,
        "\
entity_types:
  - name: Branch
    keys: [name]
    properties:
      name: {type: string, required: true}
      city: {type: string}
  - name: Member
    keys: [name]
    properties:
      name: {type: string, required: true}
      home_branch: {type: ref:Branch}
  - name: Copy
    keys: [copy_code]
    properties:
      copy_code: {type: string, required: true}
      title: {type: string}
      branch: {type: ref:Branch}
  - name: Hold
    keys: [hold_code]
    properties:
      hold_code: {type: string, required: true}
      member: {type: ref:Member}
      copy: {type: ref:Copy}
  - name: Loan
    keys: [loan_code]
    properties:
      loan_code: {type: string, required: true}
      member: {type: ref:Member}
      copy: {type: ref:Copy}
      loan_date: {type: date}
      ready_date: {type: date}
      fine_amount: {type: integer}
relation_types: []
",
    )
    .unwrap();
    std::fs::write(
        lib_dir.join("branches.csv"),
        "name,city\nCentral,Seoul\nHarbor,Busan\n",
    )
    .unwrap();
    std::fs::write(
        lib_dir.join("members.csv"),
        "name,home_branch\nNaru Sol,Central\nNaru Song,Harbor\nMina Park,Central\n",
    )
    .unwrap();
    std::fs::write(
        lib_dir.join("copies.csv"),
        "copy_code,title,branch\nCP-1,Rust in Action,Central\nCP-2,Lean Proofs,Harbor\nCP-3,Graph Algorithms,Central\n",
    )
    .unwrap();
    std::fs::write(
        lib_dir.join("holds.csv"),
        "hold_code,member,copy\nHD-1,Mina Park,CP-1\nHD-2,Naru Song,CP-2\n",
    )
    .unwrap();
    std::fs::write(
        lib_dir.join("loans.csv"),
        "loan_code,member,copy,loan_date,ready_date,fine_amount\nLN-1,Naru Sol,CP-2,2026-04-28,2026-05-03,50\nLN-2,Naru Sol,CP-1,2026-05-10,2026-05-12,80\nLN-3,Naru Song,CP-3,2026-05-15,2026-06-02,30\nLN-4,Naru Song,CP-1,2026-05-20,2026-06-05,20\n",
    )
    .unwrap();

    let lib_aom = json_of(&[
        lib_dir.to_str().unwrap(),
        "--merge",
        "--offline",
        "-m",
        "strict",
        "--schema",
        lib_yaml.to_str().unwrap(),
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&lib_aom, "MOL-166 library ref schema auto_ontology_mcp");
    let lib_aom_path = dir.path().join("lib_aom.json");
    std::fs::write(
        &lib_aom_path,
        serde_json::to_string_pretty(&lib_aom).unwrap(),
    )
    .unwrap();
    let lib_export_path = dir.path().join("lib_export.json");
    std::fs::write(
        &lib_export_path,
        serde_json::to_string_pretty(&aom_bundle_to_export_ontology(&lib_aom)).unwrap(),
    )
    .unwrap();

    let lib_from_aom = json_of(&[
        lib_dir.to_str().unwrap(),
        "--merge",
        "--offline",
        "-m",
        "strict",
        "--schema",
        lib_aom_path.to_str().unwrap(),
        "-f",
        "property_graph",
    ]);
    let lib_from_export = json_of(&[
        lib_dir.to_str().unwrap(),
        "--merge",
        "--offline",
        "-m",
        "strict",
        "--schema",
        lib_export_path.to_str().unwrap(),
        "-f",
        "property_graph",
    ]);
    for (kind, doc) in [
        ("auto_ontology_mcp", &lib_from_aom),
        ("export_ontology", &lib_from_export),
    ] {
        let rts: Vec<(&str, &str, &str)> = doc["schema"]["relation_types"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["name"].as_str().unwrap(),
                    r["source"].as_str().unwrap(),
                    r["target"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            rts,
            [
                ("HOME_BRANCH", "Member", "Branch"),
                ("BRANCH", "Copy", "Branch"),
                ("COPY", "Hold", "Copy"),
                ("MEMBER", "Hold", "Member"),
                ("COPY_LOAN", "Loan", "Copy"),
                ("MEMBER_LOAN", "Loan", "Member"),
            ],
            "library ({kind})"
        );
        assert_eq!(
            doc["relations"].as_array().unwrap().len(),
            18,
            "library ({kind})"
        );
    }
    assert_mol166_iii_to_i_preserved(&lib_from_aom, &lib_from_export, "library aom vs export");

    // Re-export the extracted graph back to `auto_ontology_mcp` and re-extract once more.
    let lib_round2_aom = json_of(&[
        lib_dir.to_str().unwrap(),
        "--merge",
        "--offline",
        "-m",
        "strict",
        "--schema",
        lib_export_path.to_str().unwrap(),
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&lib_round2_aom, "MOL-166 library round-2 auto_ontology_mcp");
    let lib_round2_path = dir.path().join("lib_round2_aom.json");
    std::fs::write(
        &lib_round2_path,
        serde_json::to_string_pretty(&lib_round2_aom).unwrap(),
    )
    .unwrap();
    let lib_round2_pg = json_of(&[
        lib_dir.to_str().unwrap(),
        "--merge",
        "--offline",
        "-m",
        "strict",
        "--schema",
        lib_round2_path.to_str().unwrap(),
        "-f",
        "property_graph",
    ]);
    assert_mol166_iii_to_i_preserved(&lib_from_export, &lib_round2_pg, "library round-2 III->I");
}

/// Group B with relation rules and declared relation metadata on relation types from a
/// concrete entity type, plus a relation type from any type (`*`) that has no Term.
const RELATION_RULES_SCHEMA: &str = r#"entity_types:
  - name: Staff
    properties: { name: { type: string, required: true } }
    keys: [name]
  - name: Employee
    subclass_of: Staff
    properties:
      name: { type: string, required: true }
      title: { type: string }
    keys: [name]
  - name: Product
    properties: { name: { type: string, required: true } }
    keys: [name]
  - name: Team
    properties: { name: { type: string, required: true } }
    keys: [name]
relation_types:
  - { name: WORKS_WITH, source: Employee, target: Employee, iri: "https://example.org/worksWith", same_as: ["http://xmlns.com/foaf/0.1/knows"], subclass_of: RELATED_TO, disjoint_with: [MENTORS] }
  - { name: MENTORS, source: Employee, target: Employee }
  - { name: MANAGES, source: Employee, target: Product, cardinality: one_to_one }
  - { name: MEMBER_OF, source: Employee, target: Team, cardinality: many_to_one }
  - { name: BUILT_BY, source: Product, target: Team, cardinality: many_to_one }
  - { name: RELATED_TO, source: "*", target: "*" }
  - { name: LOCATED_IN, source: "*", target: Team, iri: "https://example.org/locatedIn" }
constraints:
  - { kind: irreflexive, target: MANAGES }
  - { kind: asymmetric, target: MENTORS }
  - { kind: reflexive, target: WORKS_WITH }
  - { kind: property_chain, target: BUILT_BY, params: { chain: [MANAGES, BUILT_BY] } }
  - { kind: asymmetric, target: LOCATED_IN }
"#;

/// The relation types and relation rules of a `property_graph` schema, in a form two
/// schemas can be compared in.
fn relation_rules_of(schema: &Value) -> (Vec<String>, Vec<String>) {
    let mut rts: Vec<String> = schema["relation_types"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["source"] != "*")
        .map(|r| {
            format!(
                "{} {} -> {} iri={} same_as={} subclass_of={} disjoint_with={}",
                r["name"],
                r["source"],
                r["target"],
                if r["iri_source"] == "builtin" {
                    &Value::Null
                } else {
                    &r["iri"]
                },
                r.get("same_as").unwrap_or(&json!([])),
                r["subclass_of"],
                r.get("disjoint_with").unwrap_or(&json!([]))
            )
        })
        .collect();
    rts.sort();
    let mut rules: Vec<String> = schema["constraints"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| {
            ["irreflexive", "asymmetric", "reflexive", "property_chain"]
                .contains(&c["kind"].as_str().unwrap_or(""))
        })
        .map(|c| format!("{} {} {}", c["kind"], c["target"], c["params"]))
        .collect();
    rules.sort();
    (rts, rules)
}

#[test]
fn concrete_source_relation_rules_and_metadata_round_trip_through_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let schema = dir.path().join("rules.yaml");
    std::fs::write(&schema, RELATION_RULES_SCHEMA).unwrap();
    let schema = schema.to_str().unwrap();
    let original = json_of(&[GROUP_B, "--schema", schema, "--offline", "-m", "strict"]);
    let (rts, rules) = relation_rules_of(&original["schema"]);
    assert_eq!(rules.len(), 5, "{rules:#?}");

    let aom = json_of(&[
        GROUP_B,
        "--schema",
        schema,
        "--offline",
        "-m",
        "strict",
        "-f",
        "auto_ontology_mcp",
    ]);
    check_contract(&aom, "relation rules on source Terms");
    let term = |name: &str| -> Vec<Value> {
        aom["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .and_then(|e| e["ontology"]["constraints"].as_array().cloned())
            .unwrap_or_default()
    };
    let employee = term("Employee");
    for (kind, target) in [
        ("irreflexive", "MANAGES"),
        ("asymmetric", "MENTORS"),
        ("reflexive", "WORKS_WITH"),
    ] {
        assert!(
            employee
                .iter()
                .any(|c| c["kind"] == kind && c["target"] == target),
            "{kind} {target}: {employee:#?}"
        );
    }
    let meta = employee
        .iter()
        .find(|c| c["kind"] == "relation_type" && c["target"] == "WORKS_WITH")
        .expect("WORKS_WITH metadata on the Employee Term");
    assert_eq!(
        meta["params"],
        json!({
            "iri": "https://example.org/worksWith",
            "same_as": ["http://xmlns.com/foaf/0.1/knows"],
            "subclass_of": "RELATED_TO",
            "disjoint_with": ["MENTORS"]
        })
    );
    assert!(term("Product")
        .iter()
        .any(|c| c["kind"] == "property_chain" && c["target"] == "BUILT_BY"));
    // A relation from any type has no Term: its rule and IRI are not sent anywhere.
    assert!(!aom["entities"].to_string().contains("LOCATED_IN"));

    // Only what rides on the `*` relation is still reported lost.
    let ws = warnings(&aom);
    assert_eq!(
        warning(&ws, "the store keeps no constraints"),
        "auto_ontology_mcp: the store keeps no constraints (1): asymmetric LOCATED_IN"
    );
    assert_eq!(
        warning(&ws, "relation type iri"),
        "auto_ontology_mcp: the store keeps no relation type iri, same_as, subclass_of and disjoint_with (1): LOCATED_IN iri https://example.org/locatedIn"
    );

    // I -> III -> I: the output read back as a schema restores every rule and link.
    let p = dir.path().join("aom.json");
    std::fs::write(&p, aom.to_string()).unwrap();
    let again = json_of(&[
        GROUP_B,
        "--schema",
        p.to_str().unwrap(),
        "--offline",
        "-m",
        "strict",
    ]);
    let (rts2, rules2) = relation_rules_of(&again["schema"]);
    let lost_rule = "\"asymmetric\" \"LOCATED_IN\" null";
    assert_eq!(
        rules2,
        rules
            .iter()
            .filter(|r| *r != lost_rule)
            .cloned()
            .collect::<Vec<_>>()
    );
    let declared = |rts: &[String]| -> Vec<String> {
        rts.iter()
            .filter(|r| !r.contains("LOCATED_IN"))
            .map(|r| r.replace("\"cardinality\"", ""))
            .collect()
    };
    assert_eq!(declared(&rts2), declared(&rts));
    // RELATED_TO has no column of its own: it comes back as an open relation type.
    assert!(again["schema"]["relation_types"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "RELATED_TO" && r["source"] == "*" && r["target"] == "*"));
    assert!(
        !warnings(&again).iter().any(|w| w.contains("not read")),
        "{:#?}",
        warnings(&again)
    );
}

#[test]
fn loss_report_counts_only_wildcard_source_relation_rules_for_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let schema = dir.path().join("rules.yaml");
    std::fs::write(&schema, RELATION_RULES_SCHEMA).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("RUST_LOG")
        .args(["extract", GROUP_B, "--schema", schema.to_str().unwrap()])
        .args([
            "--offline",
            "-m",
            "strict",
            "-f",
            "auto_ontology_mcp",
            "--loss-report",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: Value = String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["format"] == "auto_ontology_mcp")
        .expect("a loss report on stderr");
    let losses = report["losses"].as_array().unwrap();
    let lost = |f: &str| losses.iter().find(|l| l["feature"] == f);
    let preserved = report["preserved_features"].as_array().unwrap();
    assert_eq!(report["preserves_inheritance"], true, "{report:#}");
    for f in ["reflexive", "property_chain", "property_disjoint_with"] {
        assert!(lost(f).is_none(), "{f}: {report:#}");
        assert!(preserved.contains(&json!(f)), "{f}: {report:#}");
    }
    // MENTORS (from Employee) is kept, LOCATED_IN (from any type) is not.
    let asym = lost("asymmetric").expect("asymmetric LOCATED_IN lost");
    assert_eq!(asym["count"], 1);
    assert!(
        asym["reason"].as_str().unwrap().contains("1 of 2"),
        "{asym}"
    );
}

/// `export_with_saved_queries.json` holds one example query with `sql`, one `kind: "query"`
/// SQL attribute and one deprecated one (AOM-299 grounds `validate_sql` on the first two).
/// The fingerprints below were computed apart from this crate, with Python's
/// `hashlib.sha256(" ".join(sql.split()).encode()).hexdigest()`.
const LARGE_ORDERS_SHA256: &str =
    "19c8c01d8a3eb3236c20195e7cd10683a325623149e947195badb99a9b7841e7";
const COUNT_ORDERS_SHA256: &str =
    "43ae9889ebeda610c00b9a69ee62223309416f4be6927b66deea1bd3f5ef9608";

fn orders_csv(dir: &Path) -> String {
    let csv = dir.join("orders.csv");
    std::fs::write(&csv, "order_id,amount\nO-1,120\nO-2,40\n").unwrap();
    csv.to_str().unwrap().to_string()
}

fn extract_orders(csv: &str, schema: &str, format: &str) -> Vec<u8> {
    cli(&[
        csv,
        "--schema",
        schema,
        "--offline",
        "-m",
        "strict",
        "-f",
        format,
    ])
}

#[test]
fn saved_queries_from_an_export_reach_property_graph() {
    let dir = tempfile::tempdir().unwrap();
    let csv = orders_csv(dir.path());
    let schema = format!("{FIXTURES}/export_with_saved_queries.json");
    let pg: Value =
        serde_json::from_slice(&extract_orders(&csv, &schema, "property_graph")).unwrap();
    assert_eq!(
        pg["schema"]["saved_queries"],
        json!([
            {
                "name": "large_orders",
                "sql": "SELECT  order_id,\n  amount\nFROM orders\nWHERE amount > 100",
                "source": "sql_attribute",
                "term": "Order",
                "fingerprint": LARGE_ORDERS_SHA256,
            },
            {
                "name": "How many orders are there?",
                "sql": "SELECT count(*) AS n FROM orders",
                "source": "example_query",
                "fingerprint": COUNT_ORDERS_SHA256,
            },
        ]),
        "the deprecated `legacy_total` is left out: {:#}",
        pg["schema"]
    );
    // Example queries with `sql` are read now, so they are no longer reported as unread.
    let warnings = pg["meta"]["warnings"].to_string();
    assert!(!warnings.contains("example queries"), "{warnings}");
    // The `property_graph` schema reads back as a schema with the same saved queries.
    let back: OntologySchema = serde_json::from_value(pg["schema"].clone()).unwrap();
    assert_eq!(back.saved_queries.len(), 2);
    assert_eq!(back.saved_queries[0].fingerprint, LARGE_ORDERS_SHA256);
    assert_eq!(
        ontology_engine::schema::sql_fingerprint("  SELECT count(*)\tAS n\n FROM orders "),
        COUNT_ORDERS_SHA256
    );
}

#[test]
fn saved_queries_have_no_tool_argument_so_aom_output_lists_them_in_warnings() {
    let dir = tempfile::tempdir().unwrap();
    let csv = orders_csv(dir.path());
    let schema = format!("{FIXTURES}/export_with_saved_queries.json");
    let aom: Value =
        serde_json::from_slice(&extract_orders(&csv, &schema, "auto_ontology_mcp")).unwrap();
    check_contract(&aom, "orders.csv, export with saved queries");
    let raw = aom.to_string();
    for key in ["saved_queries", "sql_attributes", "example_queries"] {
        assert!(
            !raw.contains(&format!("\"{key}\"")),
            "{key} was sent: {raw}"
        );
    }
    let warnings: Vec<&str> = aom["meta"]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .filter(|w| w.contains("the store keeps no saved queries (2)"))
        .collect();
    assert_eq!(warnings.len(), 1, "{:#}", aom["meta"]);
    assert!(warnings[0].contains(LARGE_ORDERS_SHA256), "{}", warnings[0]);
    assert!(warnings[0].contains(COUNT_ORDERS_SHA256), "{}", warnings[0]);
    assert!(!warnings[0].contains("legacy_total"), "{}", warnings[0]);
}

#[test]
fn without_saved_queries_the_property_graph_output_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let csv = orders_csv(dir.path());
    let raw =
        std::fs::read_to_string(format!("{FIXTURES}/export_with_saved_queries.json")).unwrap();
    let mut export: Value = serde_json::from_str(&raw).unwrap();
    export["terms"][0]["sql_attributes"] = json!([]);
    export["example_queries"] = json!([]);
    let plain = dir.path().join("export_without_saved_queries.json");
    std::fs::write(&plain, export.to_string()).unwrap();
    let with: Value = serde_json::from_slice(&extract_orders(
        &csv,
        &format!("{FIXTURES}/export_with_saved_queries.json"),
        "property_graph",
    ))
    .unwrap();
    let bytes = extract_orders(&csv, plain.to_str().unwrap(), "property_graph");
    assert!(
        !String::from_utf8_lossy(&bytes).contains("saved_queries"),
        "an export without saved queries writes no `saved_queries` key"
    );
    let without: Value = serde_json::from_slice(&bytes).unwrap();
    let mut expected = with["schema"].clone();
    expected.as_object_mut().unwrap().remove("saved_queries");
    // Same schema bytes as before the saved queries existed: key order included.
    assert_eq!(
        serde_json::to_string(&without["schema"]).unwrap(),
        serde_json::to_string(&expected).unwrap()
    );
    assert_eq!(without["entities"], with["entities"]);
    // An empty list is not serialized either, so older schemas round-trip byte for byte.
    let empty = OntologySchema::default();
    assert_eq!(
        serde_json::to_string(&empty).unwrap(),
        r#"{"entity_types":[],"relation_types":[],"constraints":[]}"#
    );
}

// ---- AOM-304: the official `export_ontology.v1.schema.json` and its two fixtures ----

fn v1_fixture(name: &str) -> Value {
    let raw = std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap();
    if name.ends_with(".yaml") {
        serde_yaml::from_str(&raw).unwrap()
    } else {
        serde_json::from_str(&raw).unwrap()
    }
}

fn export_schema_errors(doc: &Value) -> Vec<String> {
    let schema = v1_fixture("export_ontology.v1.schema.json");
    let mut errs = Vec::new();
    validate(&schema, doc, "export", &mut errs);
    errs
}

/// Loads a fixture the way `--schema` does and returns its entity names, relation types
/// (`NAME Source -> Target`), and the kinds its `auto-ontology-mcp export` warnings name.
fn read_v1(name: &str) -> (OntologySchema, Vec<String>, Vec<String>, Vec<String>) {
    let (schema, warnings) =
        ontology_engine::cli::load_schema_with_warnings(Path::new(&format!("{FIXTURES}/{name}")))
            .unwrap();
    let entities = schema.entity_types.iter().map(|e| e.name.clone()).collect();
    let relations = schema
        .relation_types
        .iter()
        .map(|r| format!("{} {} -> {}", r.name, r.source, r.target))
        .collect();
    let mut kinds = Vec::new();
    for w in warnings
        .iter()
        .filter(|w| w.starts_with("auto-ontology-mcp export:"))
    {
        assert!(
            !w.contains("export_ontology.v1"),
            "{name} matches its own schema: {w}"
        );
        let kind = w
            .strip_prefix("auto-ontology-mcp export: ")
            .and_then(|r| r.split(" not read (").next())
            .unwrap();
        kinds.push(kind.to_string());
    }
    (schema, entities, relations, kinds)
}

#[test]
fn aom_v1_knowledge_fixture_reads_as_a_schema() {
    let (schema, entities, relations, kinds) = read_v1("export_ontology.v1.knowledge.yaml");
    // The two entity Terms with a `spec`; the built-in tables and concepts are skipped.
    assert_eq!(entities, ["Company", "Person"]);
    assert_eq!(relations, ["EMPLOYER Person -> Company"]);
    let person = &schema.entity_types[1];
    assert_eq!(person.keys, ["email"]);
    assert_eq!(
        person.properties["email"].enum_values.as_deref(),
        Some(&["a@x.io".to_string()][..])
    );
    assert_eq!(person.properties["email"].unit.as_deref(), Some("address"));
    // What OA cannot hold: a link to or from a concept Term (`Agent` is no entity here,
    // `Revenue part_of Income` joins two concepts) and a free-text constraint.
    assert_eq!(
        kinds,
        [
            "term_relations to a concept",
            "term_relations from a concept",
            "constraints"
        ]
    );
    // The same document as `--known-entities`: its current and retired rows.
    let raw =
        std::fs::read_to_string(format!("{FIXTURES}/export_ontology.v1.knowledge.yaml")).unwrap();
    let known = ontology_engine::schema::parse_known_entities(&raw).unwrap();
    let names: Vec<(&str, &str, bool)> = known
        .iter()
        .map(|k| (k.entity_type.as_str(), k.name.as_str(), k.is_current()))
        .collect();
    assert_eq!(
        names,
        [
            ("Company", "Acme", true),
            ("Person", "a@x.io", true),
            ("Company", "Acme", false),
            ("Company", "Gamma", false)
        ]
    );
}

#[test]
fn aom_v1_relational_fixture_reads_as_a_schema() {
    let (schema, entities, relations, kinds) = read_v1("export_ontology.v1.relational.json");
    assert_eq!(
        entities,
        [
            "City",
            "Customer",
            "Employee",
            "Order",
            "Order Line",
            "Product",
            "Product Category",
            "Region",
            "State",
            "Tag"
        ]
    );
    // The joins with a declared key become relation types.
    assert_eq!(
        relations,
        [
            "ORDER Order Line -> Order",
            "PARENT_CATEGORY Product Category -> Product Category",
            "CATEGORY Product -> Product Category",
            "REGION State -> Region"
        ]
    );
    // A Term column's `synonyms` are the property's aliases.
    let line = schema
        .entity_types
        .iter()
        .find(|e| e.name == "Order Line")
        .unwrap();
    assert_eq!(line.properties["quantity"].aliases, ["Units"]);
    // What OA cannot hold: a join with neither a ref column nor a declared key (its
    // direction and name are a guess), and glossary entries.
    assert_eq!(kinds, ["table relationships", "glossary entries"]);
}

#[test]
fn oa_export_fixtures_pass_the_official_export_schema() {
    let mut names: Vec<String> = std::fs::read_dir(FIXTURES)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| {
            (n.starts_with("export_") || n.starts_with("store_export_"))
                && (n.ends_with(".json") || n.ends_with(".yaml"))
                && n != "export_ontology.v1.schema.json"
        })
        .collect();
    names.sort();
    assert!(names.len() >= 8, "{names:?}");
    for name in &names {
        let doc = v1_fixture(name);
        assert_eq!(doc["format"], "auto-ontology-mcp/v1", "{name}");
        let errs = export_schema_errors(&doc);
        assert!(errs.is_empty(), "{name}:\n{}", errs.join("\n"));
        // The reader's own check agrees with the official schema.
        let problems = ontology_engine::schema::aom::export_problems(&doc);
        assert!(problems.is_empty(), "{name}: {problems:?}");
    }
}

#[test]
fn a_broken_export_fails_both_the_official_schema_and_the_reader_check() {
    let mut doc = v1_fixture("export_ontology.v1.relational.json");
    doc["terms"][3].as_object_mut().unwrap().insert(
        "spec".into(),
        json!({"columns": [{"name": "customer_id", "type": "ref:Client"}]}),
    );
    let errs = export_schema_errors(&doc);
    assert_eq!(errs, ["export.terms[3].spec: missing required `table`"]);
    assert_eq!(
        ontology_engine::schema::aom::export_problems(&doc),
        [
            "terms[3].spec.table: Field required",
            "terms[3].spec.columns[0].type: no Term named `Client` to refer to"
        ]
    );
}

// ---- AOM-308: `ingest_ontology_anything` copies `auto_ontology_mcp:` lines ----

use ontology_engine::serializer::auto_ontology_mcp::{
    fold_store_loss_lines, STORE_LOSS_MAX_CHARS, STORE_LOSS_MAX_LINES, STORE_LOSS_PREFIX,
};

/// The lines this output writes with [`STORE_LOSS_PREFIX`]; each says what the store did
/// not receive.
const STORE_LOSS_HEADS: &[&str] = &[
    "auto_ontology_mcp: the store keeps no ",
    "auto_ontology_mcp: omitted invalid temporal metadata (",
    "auto_ontology_mcp: omitted ",
];

#[test]
fn store_loss_lines_are_the_only_lines_with_the_prefix_aom_copies() {
    let dir = tempfile::tempdir().unwrap();
    let csv = orders_csv(dir.path());
    // A schema with saved queries (from the AOM export) and a rule the store cannot keep:
    // an asymmetric relation type from any type has no Term to ride on.
    let pg: Value = serde_json::from_slice(&extract_orders(
        &csv,
        &format!("{FIXTURES}/export_with_saved_queries.json"),
        "property_graph",
    ))
    .unwrap();
    let mut schema = pg["schema"].clone();
    schema["relation_types"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "LOCATED_IN", "source": "*", "target": "Order"}));
    schema["constraints"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind": "asymmetric", "target": "LOCATED_IN"}));
    let path = dir.path().join("schema.json");
    std::fs::write(&path, schema.to_string()).unwrap();
    let aom: Value = serde_json::from_slice(&extract_orders(
        &csv,
        path.to_str().unwrap(),
        "auto_ontology_mcp",
    ))
    .unwrap();
    check_contract(
        &aom,
        "orders.csv, saved queries and a rule the store cannot keep",
    );
    let ws = warnings(&aom);
    let copied: Vec<&String> = ws
        .iter()
        .filter(|w| w.starts_with(STORE_LOSS_PREFIX))
        .collect();
    assert!(
        copied
            .iter()
            .any(|w| w.starts_with("auto_ontology_mcp: the store keeps no saved queries (2): ")),
        "{copied:#?}"
    );
    assert!(
        copied
            .iter()
            .any(|w| w.starts_with("auto_ontology_mcp: the store keeps no constraints (1): ")),
        "{copied:#?}"
    );
    for w in &copied {
        assert!(
            STORE_LOSS_HEADS.iter().any(|h| w.starts_with(h)),
            "a prefixed line that is no delivery loss reaches the store's warnings: {w}"
        );
    }
    assert!(copied.len() <= STORE_LOSS_MAX_LINES, "{copied:#?}");
}

#[test]
fn more_than_twenty_store_loss_lines_fold_into_the_last_one() {
    let lines: Vec<String> = (1..=25)
        .map(|i| format!("auto_ontology_mcp: the store keeps no kind {i} (1): item {i}"))
        .collect();
    let folded = fold_store_loss_lines(lines.clone());
    assert_eq!(folded.len(), 20);
    assert_eq!(folded[..19], lines[..19]);
    assert_eq!(
        folded[19],
        "auto_ontology_mcp: 6 more store-loss line(s): the store keeps no kind 20; \
         the store keeps no kind 21; the store keeps no kind 22; the store keeps no kind 23; \
         the store keeps no kind 24; the store keeps no kind 25"
    );
    // Twenty or fewer stay as they are.
    assert_eq!(fold_store_loss_lines(lines[..20].to_vec()), lines[..20]);
    // A fold of many long heads stays within the 500 characters the store keeps.
    let long: Vec<String> = (0..60)
        .map(|i| {
            format!(
                "auto_ontology_mcp: the store keeps no {} {i} (1): x",
                "k".repeat(40)
            )
        })
        .collect();
    let folded = fold_store_loss_lines(long);
    assert_eq!(folded.len(), 20);
    assert!(folded[19].chars().count() <= STORE_LOSS_MAX_CHARS);
    assert!(folded[19].starts_with("auto_ontology_mcp: 41 more store-loss line(s): "));
    assert!(folded[19].ends_with(" ..."));
}

/// Mission 235 counterexample: an export whose example queries have no `sql` (none is
/// saved) must keep the `meta.warnings` line written before saved queries were read.
#[test]
fn saved_query_absent_preserves_legacy_warning_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let csv = orders_csv(dir.path());
    let raw =
        std::fs::read_to_string(format!("{FIXTURES}/export_with_saved_queries.json")).unwrap();
    let mut export: Value = serde_json::from_str(&raw).unwrap();
    export["terms"][0]["sql_attributes"] = json!([]);
    export["example_queries"] = json!([{"question": "Which orders?"}]);
    let path = dir.path().join("export_without_sql.json");
    std::fs::write(&path, export.to_string()).unwrap();
    let pg: Value = serde_json::from_slice(&extract_orders(
        &csv,
        path.to_str().unwrap(),
        "property_graph",
    ))
    .unwrap();
    assert!(
        pg["schema"].get("saved_queries").is_none(),
        "{:#}",
        pg["schema"]
    );
    let ws = warnings(&pg);
    let examples: Vec<&String> = ws
        .iter()
        .filter(|w| w.contains("example queries"))
        .collect();
    assert_eq!(
        examples,
        ["auto-ontology-mcp export: example queries not read (1): Which orders?"]
    );
}
