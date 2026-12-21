//! A `number` or `integer` property reads a value only when the whole value is a number:
//! accounting brackets, the Unicode minus and the Korean and Japanese `△`/`▲` read as
//! negative, and a range, a fraction, a hex code or a `CR`/`DR` mark is held as
//! `schema_violation` with a reason, never read as the digits it happens to hold.
//! Offline, no API key.

use serde_json::Value;
use std::path::Path;
use std::process::Command;

const ROWS_CSV: &str = "name,amount,count
A,(500),1
B,\"$(75.00)\",2
C,−500,3
D,△40,4
E,▲500,5
F,10~20,6
G,10 – 20,7
H,12 to 15,8
I,1/2,9
J,3x4,10
K,0x10,11
L,4B,12
M,v2.1,13
N,500 CR,14
O,7 DR,15
P,1.5M,16
Q,12k,17
R,1,18.5
";

const ROWS_SCHEMA: &str = "entity_types:
  - name: Row
    properties:
      name: { type: string, required: true }
      amount: { type: number }
      count: { type: integer }
";

/// `extract <file> --offline [-s <yaml> -m strict]`, parsed.
fn extract(dir: &Path, file: &str, body: &str, schema: Option<&str>) -> Value {
    std::fs::write(dir.join(file), body).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ontology-anything"));
    cmd.current_dir(dir)
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .args(["extract", file, "--offline"]);
    if let Some(schema) = schema {
        std::fs::write(dir.join("schema.yaml"), schema).unwrap();
        cmd.args(["-s", "schema.yaml", "-m", "strict"]);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("stdout is JSON")
}

fn props<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["properties"]["name"] == name)
        .map(|e| &e["properties"])
        .unwrap_or_else(|| panic!("no entity {name}: {v}"))
}

/// The `detail` of the held value of `prop` on the entity `name`.
fn held<'a>(v: &'a Value, name: &str, prop: &str) -> &'a Value {
    v["held"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == name && h["detail"]["property"] == prop)
        .map(|h| {
            assert_eq!(h["reason"], "schema_violation", "{h}");
            &h["detail"]
        })
        .unwrap_or_else(|| panic!("{name}.{prop} not held: {}", v["held"]))
}

fn warnings(v: &Value) -> Vec<&str> {
    v["meta"]["warnings"]
        .as_array()
        .map(|w| w.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

#[test]
fn schema_numbers_keep_their_sign_and_hold_what_is_no_number() {
    let dir = tempfile::tempdir().unwrap();
    let v = extract(dir.path(), "in.csv", ROWS_CSV, Some(ROWS_SCHEMA));

    for (name, want) in [
        ("A", -500.0),
        ("B", -75.0),
        ("C", -500.0),
        ("D", -40.0),
        ("E", -500.0),
        ("P", 1_500_000.0),
        ("Q", 12_000.0),
        ("R", 1.0),
    ] {
        assert_eq!(props(&v, name)["amount"].as_f64(), Some(want), "{name}");
    }
    for (name, written, why) in [
        ("F", "10~20", "range"),
        ("G", "10 – 20", "range"),
        ("H", "12 to 15", "range"),
        ("I", "1/2", "not_a_number"),
        ("J", "3x4", "not_a_number"),
        ("K", "0x10", "not_a_number"),
        ("L", "4B", "not_a_number"),
        ("M", "v2.1", "not_a_number"),
        ("N", "500 CR", "ambiguous_sign"),
        ("O", "7 DR", "ambiguous_sign"),
    ] {
        // No number other than the source's own goes into the entity.
        assert!(
            props(&v, name).get("amount").is_none(),
            "{name}: {}",
            props(&v, name)
        );
        let d = held(&v, name, "amount");
        assert_eq!(d["value"], written, "{d}");
        assert_eq!(d["rule"], "type", "{d}");
        assert_eq!(d["why"], why, "{d}");
    }
    // An integer property holds `18.5` instead of cutting it.
    assert!(props(&v, "R").get("count").is_none());
    assert_eq!(held(&v, "R", "count")["why"], "not_integer");
    assert_eq!(props(&v, "A")["count"], 1);

    let w = warnings(&v);
    for line in [
        "Row.amount: 3 value(s) not read as number (range)",
        "Row.amount: 5 value(s) not read as number (not_a_number)",
        "Row.amount: 2 value(s) not read as number (ambiguous_sign)",
        "Row.count: 1 value(s) not read as integer (not_integer)",
    ] {
        assert!(w.contains(&line), "{line} missing in {w:?}");
    }
}

#[test]
fn json_values_read_as_numbers_the_same_way() {
    let dir = tempfile::tempdir().unwrap();
    let schema = "entity_types:
  - name: Item
    properties:
      name: { type: string, required: true }
      price: { type: number }
";
    let json =
        r#"[{"name":"B","price":"10~20"},{"name":"C","price":"(5)"},{"name":"D","price":"−2.5"}]"#;
    let v = extract(dir.path(), "in.json", json, Some(schema));
    assert!(props(&v, "B").get("price").is_none(), "{}", props(&v, "B"));
    let d = held(&v, "B", "price");
    assert_eq!(d["value"], "10~20");
    assert_eq!(d["why"], "range");
    assert_eq!(props(&v, "C")["price"].as_f64(), Some(-5.0));
    assert_eq!(props(&v, "D")["price"].as_f64(), Some(-2.5));
    assert!(warnings(&v).contains(&"Item.price: 1 value(s) not read as number (range)"));
}

#[test]
fn with_and_without_a_schema_a_cell_reads_as_the_same_number() {
    let dir = tempfile::tempdir().unwrap();
    let csv = "name,amount\nA,(500)\nC,−500\nD,△40\nX,1200\n";
    let typed = extract(dir.path(), "in.csv", csv, Some(ROWS_SCHEMA));
    let bare = extract(dir.path(), "in.csv", csv, None);
    for (name, want) in [("A", -500.0), ("C", -500.0), ("D", -40.0), ("X", 1200.0)] {
        assert_eq!(props(&typed, name)["amount"].as_f64(), Some(want), "{name}");
        assert_eq!(props(&bare, name)["amount"].as_f64(), Some(want), "{name}");
    }
}

#[test]
fn a_declared_unit_still_reads_its_values_first() {
    let dir = tempfile::tempdir().unwrap();
    let schema = "entity_types:
  - name: Rope
    properties:
      name: { type: string, required: true }
      len: { type: number, unit: m }
";
    let v = extract(
        dir.path(),
        "in.csv",
        "name,len\nA,1.5M\nB,3 m\nC,250 cm\n",
        Some(schema),
    );
    // `M` is no metre and no multiplier here: the unit check holds it as before.
    assert!(props(&v, "A").get("len").is_none());
    let d = held(&v, "A", "len");
    assert_eq!(d["rule"], "unit", "{d}");
    assert_eq!(props(&v, "B")["len"].as_f64(), Some(3.0));
    assert_eq!(props(&v, "C")["len"].as_f64(), Some(2.5));
}
