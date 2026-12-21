# property_graph contract fixtures

`example.json` is the `property_graph` output for `team.csv` with `team.schema.yaml`,
written by:

```bash
ontology-anything extract tests/fixtures/property_graph/team.csv \
  --schema tests/fixtures/property_graph/team.schema.yaml \
  --offline -m strict -f property_graph -o example.json
```

`meta.contract` is `ontology-anything-property-graph` and `meta.contract_version` is
`1.5`. 1.1 adds `schema.entity_types[].auto_ontology_mcp` (`table` and `columns`, property
name to column name), the names the same input gets in the `auto_ontology_mcp` output.
1.2 adds both ends to every `held[]` relation: `source_name`, `target_name`,
`source_type`, `target_type`, and `source_id` / `target_id` when that end is in
`entities` (an end that was itself held has a name and type but no id). `name`
(`"A -> B"`) and the other keys stay as they were. 1.3 adds `status` (`superseded` or
`retracted`) and `retracted_reason` to a fact the source corrected or withdrew. 1.4 adds
`schema.relation_types[].roles` (`[{name, type, required, multivalued, min, max}]`) and
`relations[].roles` (`{role: id}`, or `{role: [id, ...]}` for a role with several
entities) for n-ary relations, as Meta Ontology Lean reads them since MOL-120
(`dd9032f4`). `source` / `target` and `source_id` / `target_id` stay and name the first
two roles; a binary relation with properties has no `roles`. 1.5 adds `by` to every entity,
in the actor syntax Meta Ontology Lean reads since MOL-132 (`6fabc1e8`): `ai:<model>` when a
model chose its type, `source` when the source or the schema did. It also adds
`meta.entity_typed_by` (`{"ai": n, "source": m}`) when a model typed at least one;
`held-example.json` has it, since its plugin stands in for a model. `nary-example.json` is the
output for `tests/fixtures/linkml/prescriptions.csv` with
`tests/fixtures/linkml/prescription.linkml.yaml`:

```bash
ontology-anything extract tests/fixtures/linkml/prescriptions.csv \
  --schema tests/fixtures/linkml/prescription.linkml.yaml \
  --offline -m strict -f property_graph -o nary-example.json
```
A relation type from a foreign key over several columns carries `key_columns`
(`[{"source": "a", "target": "x"}, ...]`, in the key's order) and `key_name`
(auto-ontology-mcp's `lines(a, b) → pairs(x, y)`). Like the other optional rule keys
under `schema`, they appear only when the schema states such a key, so the version stays.
`meta.source_encoding` (the WHATWG name, such as `windows-1251`) and
`meta.source_encoding_method` (`bom`, `declared`, `override` or `detected`) appear only
for input that was not UTF-8, so they keep the version too; `example.json` is UTF-8 and
has neither.
`schema.saved_queries` (`[{name, sql, source, term?, fingerprint}]`) appears only when the
schema is an auto-ontology-mcp export with saved SQL (a `kind: "query"` SQL attribute that
is not deprecated, or an example query with `sql`), so it keeps the version too;
`example.json` has none. `fingerprint` is the SHA-256 of the whitespace-collapsed SQL,
while auto-ontology-mcp hashes the normalized form of SQL that parses (see
`docs/integrations.md`).
Meta Ontology Lean keeps a copy of `example.json` as its contract.
`tests/property_graph_contract.rs` fails when the output's shape (every key path and
value type) or schema drifts from it. A new key raises the minor version; renaming or
removing a key raises the major one. Regenerate the file with the command above when the
shape changes on purpose.

`different_from.json` is Meta Ontology Lean's `contracts/ontology-anything/different_from.example.json`
at acb0c7d3, copied byte for byte. Ontology Anything e645e097 wrote it with:

```bash
ontology-anything extract people.csv --schema tests/fixtures/property_graph/people.ttl \
  --offline -m strict -f property_graph
```

`people.csv` is `name\nAlex Chen\nChen\n`, and `people.ttl` is the `PEOPLE` schema of
`tests/trilogy_schemas.rs`, which reads it from this folder. Meta Ontology Lean reads its
`different_from` constraint as `diffInd` rules. `tests/property_graph_contract.rs` runs the
same command, sets `elapsed_ms` and `cache_hit` to fixed values, checks that each entity's
`by` (added in 1.5, after the copy was written) is `source` and leaves it out, and fails when
the output differs from the copy. The test writes `people.csv` itself because a CRLF checkout would
change `source_blake3`.

`held-example.json` pins the shape of `held`. It is written by:

```bash
ontology-anything extract tests/fixtures/property_graph/held.txt \
  --schema tests/fixtures/property_graph/held.schema.yaml \
  --strategy tests/fixtures/property_graph/held_plugin.py \
  -m strict --check-direction --pretty -o held-example.json
```

- `team.csv`: `examples/team.csv` with the header `employee,title,product,language,team`.
- `team.schema.yaml`: a schema where `Employee` and `Team` carry an `iri` the user wrote
  and `Product` and `MEMBER_OF` get one from the built-in schema.org table, so the
  example shows both values of `iri_source`. The pair is group B of the trilogy loop; the
auto-ontology-mcp store export it round-trips through is `../aom/store_export_group_b.json`.
- `names-a.csv`, `names-a.schema.yaml`: types and properties named in Korean (`직원`,
  `직함`), whose table and column names auto-ontology-mcp hashes (`entity_9fb47775s`,
  `col_f4d600b7`), so a reader must take them from `auto_ontology_mcp` in the schema.
- `owl-schema.ttl`: an OWL schema with rules the reader cannot hold (`owl:disjointWith`,
  `owl:equivalentClass`, `owl:inverseOf`, a class defined by an `owl:Restriction`); each
  is reported in `meta.warnings`.
- `held.txt`, `held.schema.yaml`, `held_plugin.py`: a schema with `TAKES` ends swapped
  (`Medication -> Patient`) and an offline strategy that, like a model shown the schema,
  writes `ticagrelor TAKES Elliot Marsh` when the ends are shown and `Elliot Marsh TAKES
  ticagrelor` when they are hidden. It also types the prescriber as a `Patient`, so
  `PRESCRIBED` is held as an ordinary `schema_violation`. `tests/direction_check.rs`
  runs it with and without `--check-direction`.
- `current_only.txt`, `current_only.schema.yaml`, `current_only_plugin.py`: an offline
  strategy that reads order A-17's `PLACED_BY` (`many_to_one`) to Ann Park as `superseded`
  by the edge to Ben Cho, and order B-02 as `retracted` with an edge to Carl Diaz.
  `tests/property_graph_contract.rs` (`current_only_*`) checks that `--current-only` leaves
  out the Ann Park edge, B-02 and its edge, keeps the rest unchanged and counts the three
  in `meta.warnings`; without the flag all of them stay.

`owl-rules.ttl` is an OWL schema in Turtle that states every rule `--schema` keeps
(`rdfs:subClassOf`, `owl:AllDisjointClasses`, cardinality restrictions,
`owl:FunctionalProperty` / `owl:InverseFunctionalProperty`, `owl:oneOf`, `owl:hasKey`,
a QUDT unit, `owl:IrreflexiveProperty`, `owl:differentFrom` / `owl:AllDifferent`
when the individuals share a class, the class IRIs, `owl:equivalentClass` and
`owl:equivalentProperty`), plus `owl:inverseOf` and a SHACL shape, which it cannot hold
and reports. Rule keys under `schema` (`disjoint_with`, a property's `unit`) appear only
when the input schema states them, so they leave `example.json` and the version as they
are. `tests/schema_rules.rs` also runs `held.txt` in `--mode open` beside `strict`: open
mode withholds the schema, so `TAKES` comes out in the document's direction.

`closed_world/` holds Meta Ontology Lean's closed-world fixtures at `222794eceea112f98627254abd3db0e642a3e94c`
(MOL-93, read SHACL shapes and check constraints in closed world; unchanged at `918be7a`,
MOL-96, and unchanged at `f97976a` (MOL-95), where MOL's SHACL reader took on all of SHACL Core),
copied byte for byte:
`shapes.ttl`, `data.ttl` and `property_graph.json` from `Tests/data/closed-world-ok/ontologies/`
(`shop/shapes.ttl`, `shop/data.ttl`, `staff/property_graph.json`), and `violating/data.ttl` and
`violating/property_graph.json` from `Tests/data/closed-world/ontologies/`, where Bob has no
email, Carol has two, order `o2` points at a product with status `lost` and total `ten`,
and Ben Cho has no email. Both folders
share the same `shapes.ttl`. `tests/property_graph_contract.rs` (`mol_closed_world_fixtures`)
reads the shapes with `--schema` and checks that both staff documents use only key paths
`example.json` has. Since MOL-96 the Lean kernel proves a source's whole break list when the
source has at most 300 facts, facts × (shapes + 1) at most 2,500 and at most 100 breaks;
`mol_kernel_budget_*` counts the staff document the way MOL's `oaClosedWorld` does (6 facts,
2 shapes, no break; the violating copy has 5 facts and 1 break) and checks it fits.
MOL's reader ignores `status`, so a superseded edge counts there as a current one: run with
`--current-only` to leave retired facts out. `stable_order_*` checks that two runs write
`entities` and `relations` byte for byte the same, since MOL names a break by its fact's
position.
