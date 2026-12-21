# auto-ontology-mcp contract fixtures

Copied from [auto-ontology-mcp](https://github.com/gogoymh/auto-ontology-mcp) at main
(commit `a6b38a2ee013bac732f054260760cc844bf385d9`, AOM-231: superseded and retracted facts
keep their rows through the round trip). `tests/aom_contract.rs` checks the
`auto_ontology_mcp` output against them.

- `tool_schemas.json`: the JSON Schema of the arguments of `define_entity`, `add_records`,
  `save_concept`, `save_passages`, `save_glossary`, `ingest_ontology_anything` and
  `export_ontology`, as the FastMCP server lists them (`build_server().list_tools()`, each
  tool's `parameters`). From `3db7a228` to `a6b38a2` only `export_ontology` changed (new
  `records` option, `retired_entities` in the `known_entities` text); it was added here.
  Dumped again at `97eb6e24` (AOM-256): the seven argument schemas were unchanged, so this
  file was not replaced.
  At main `a968e6405af1bd32580d2bd210a8ef64832ac962` (including AOM-269), the dump below matched all seven stored schemas, including `add_records`.
  Its handler validates `_recorded_at` and `_superseded_at` inside each record.
  At AOM-275 (`9ea0a513120e06e446b806ddc4c77acfe2d668ce`), the dump changed only the
  descriptions of `add_records.records` and `ingest_ontology_anything.payload`.
  The C7 CLI test checks those fields and the citations for both versions.
  At Auto Ontology MCP v0.9.0 (`8351f8e334e4b0b211917b9ba86747c607a270a5`, AOM-278), the
  dump matched all seven stored tool schemas with no changes. `search_text` added
  `truncated` and `passage_ref` on passage hits, and `get_source` added `passage_ref` (with
  a numeric source ID) to reopen the full passage text, `fact_status` and `warnings`.
  At main `11ef290aa25fec908a95948caaa1760e9268c2a1` (AOM-281), the dump matched all seven
  stored tool schemas with no changes; only the `datasource` argument on `search_ontology`,
  `check_answerable` and `get_query_context` expanded to accept `"*"` and comma-separated
  datasource lists.
  At main `eb55c392d7dc8a016625aefc5b7f2415811eb55b` (PR #226: AOM-290 question-guided SQL
  warnings, AOM-292 split guides under `docs/`, and AOM-296 Meta Ontology Lean `9d39ed8cab4a`
  parity review), the dump matched all seven stored tool schemas with no changes, and
  `CONTRACT_VERSION` stays `"1.6"`.
  At main `69de83eb695bfa0b0aab8032d3a267fe3a964bbb` (PR #227: AOM-299 saved-query
  provenance in `validate_sql` / `run_sql` grounding, and AOM-298 README Ontology Trilogy
  block first), the dump matched all seven stored tool schemas with no changes, and
  `CONTRACT_VERSION` stays `"1.6"`. No stored tool takes saved SQL, so
  `schema.saved_queries` stays in `property_graph` only.
  At main `73259dce66bf8ad9fbf625e0e1477d948a2a0706` (PR #229: AOM-304 export JSON
  Schema, AOM-303 fan-out `corrected_sql`, AOM-308 store-loss warnings in the ingest
  reply), the dump matched all seven stored tool schemas with no changes.
- `export_ontology.json`: an `export_ontology(format="json")` document from a knowledge
  store holding `Organization`, `Project` (with `owner: ref:Organization`) and `Person`
  (with `employer: ref:Organization` and `leads: ref:Project`) plus one concept. The
  datasource URL is replaced with a placeholder.

- `store_export_group_b.json`: what `export_ontology(format="json")` returned after the
  `auto_ontology_mcp` output for `../property_graph/team.csv` with
  `../property_graph/team.schema.yaml` (group B) was loaded into an empty store
  (`define_entity`, `add_records`, then `save_concept`, each with the output's `source`).
  Made with auto-ontology-mcp at commit `51157656b46afa2519ca0110070addad6dfd48b1`.
- `store_export_with_mappings.json`: the same store with group A
  (`Person`, `Project`, `Organization`) loaded too, then the mappings Meta Ontology Lean
  writes back: `save_concept` `Person` with `same_as Employee` and `is_a Staff`, and
  `set_relationship` `persons.name` = `employees.name`.
  Group A is the `auto_ontology_mcp` output for `examples/team.csv` with
  `examples/team.schema.yaml`, and it goes into the store before group B.

Both have the datasource URL replaced with a placeholder. They hold the BLAKE3 of both
`team.csv` files and list terms by name, so export them again at that commit when a row of
either file changes.

- `store_export_retired.json`: `export_ontology(format="json", known_entities=true)` at
  `a6b38a2` from the store of auto-ontology-mcp's
  `test_known_entities_keep_their_shape_after_a_fact_is_superseded` (Company `Acme`, CEO
  Alice superseded by Bob), plus `Beta Corp` superseded by a renamed `Beta Holdings` and
  `Gamma` retracted with a reason. `known_entities` lists the two current rows and
  `retired_entities` the three retired ones with `status` and `superseded_by`. The
  datasource URL is replaced with a placeholder. `tests/known_entities.rs`
  (`retired_entities_stay_apart`) reads it. Made with this script, run like `dump.py`
  below with the scratch home as its argument:

```python
import json, sys
from dataclasses import replace
from pathlib import Path
from auto_ontology_mcp.config import Settings
from auto_ontology_mcp.service import OntologyService
home = Path(sys.argv[1])
svc = OntologyService(replace(Settings.from_env(), home=home, store_path=home / "ontology.db",
                              token=None, vault=None, semantic_search=False))
k = svc.knowledge
k.define_entity("Company", [{"name": "name", "type": "text", "required": True},
                            {"name": "ceo", "type": "text"}], keys=["name"])
old = k.add_records("Company", [{"name": "Acme", "ceo": "Alice"}])["inserted"][0]
k.edit_records("Company", "supersede", [old], values={"ceo": "Bob"})
beta = k.add_records("Company", [{"name": "Beta Corp", "ceo": "Bea"}])["inserted"][0]
k.edit_records("Company", "supersede", [beta], values={"name": "Beta Holdings"})
gamma = k.add_records("Company", [{"name": "Gamma", "ceo": "Carol"}])["inserted"][0]
k.edit_records("Company", "retract", [gamma],
               values={"reason": "the filing named the wrong company", "valid_until": "2026-01-31"})
doc = json.loads(svc.export_ontology("knowledge", "json", known_entities=True)["document"])
print(json.dumps(doc, indent=2, ensure_ascii=False))
```

- `export_with_saved_queries.json`: hand-written in the `export_ontology` shape of
  `69de83eb`. The `Order` Term has one `kind: "query"` SQL attribute (`large_orders`) and
  one deprecated one (`legacy_total`), and `example_queries` has one entry with `sql`.
  `tests/aom_contract.rs` (`saved_queries_*`) checks `schema.saved_queries`, the SHA-256
  fingerprints against literals computed with Python's `hashlib`, that the deprecated
  attribute is left out, and that an export without saved queries writes the same output
  as before.
- `export_ontology.v1.schema.json`, `export_ontology.v1.knowledge.yaml`,
  `export_ontology.v1.relational.json`: copied unchanged from auto-ontology-mcp main
  `73259dce66bf8ad9fbf625e0e1477d948a2a0706` (AOM-304, `a335f944`, merged in `e83eddea`),
  where they are `src/auto_ontology_mcp/schemas/export_ontology.v1.schema.json` (JSON
  Schema draft 2020-12, generated by `export_format.py`) and
  `tests/data/trilogy/export_ontology.v1.knowledge.yaml` /
  `tests/data/trilogy/export_ontology.v1.relational.json`. auto-ontology-mcp is licensed
  under the Apache License 2.0 (`LICENSE` and `NOTICE` at that commit apply to these three
  files, which are unmodified). The schema is the official contract of the
  `auto-ontology-mcp/v1` documents `--schema` and `--known-entities` read.
  `tests/aom_contract.rs` reads both fixtures as `--schema` and checks every
  `export_*.json` / `store_export_*.json` fixture here against the schema. Refresh with
  `git -C <auto-ontology-mcp> show <commit>:<path> > <file>`.
- `export_with_rules.json`: hand-written, not exported. An `export_ontology` document whose
  Terms, columns, root `constraints`, `relationships` and `term_relations` state every rule
  `--schema` keeps (`subclass_of`, `disjoint_with`, `cardinality`, `enum`, `key`, `unit`,
  `constraints`, `iri`, `same_as`) plus four it cannot read. `tests/schema_rules.rs` checks
  both against the `property_graph` output and its warnings. At OA-308 the fields the
  official schema requires (`datasource.description`, each relationship's `role`,
  `is_default` and `description`, each Term's `status`, `synonyms`, `columns` and
  `sql_attributes`) were added with empty values, as was `datasource.description` in
  `export_with_saved_queries.json`, so both pass `export_ontology.v1.schema.json`.

To refresh, clone auto-ontology-mcp into a scratch folder outside this repository, check
out the commit, save the script below as `dump.py` in another scratch folder, run
`AUTO_ONTOLOGY_HOME=<scratch home> uv run python <path>/dump.py > tool_schemas.json` in the
checkout. Compare the parsed JSON with this fixture, update only the tool schemas that differ, and record the commit checked.

```python
import asyncio, json
from auto_ontology_mcp.server import build_server
tools = asyncio.run(build_server().list_tools())
names = {
    "define_entity",
    "add_records",
    "save_concept",
    "save_passages",
    "save_glossary",
    "ingest_ontology_anything",
    "export_ontology",
}
print(json.dumps({t.name: t.parameters for t in tools if t.name in names}, indent=2, sort_keys=True))
```

Bump `CONTRACT_VERSION` in `src/serializer/auto_ontology_mcp.rs` when the output shape changes.
