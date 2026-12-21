# Output Formats

[← README](../README.md)

One internal `OntologyIR`, seven projections. Pick with `-f` on the CLI or `output_format` over HTTP and gRPC. Each serializer reads only the IR, so every algorithm fills every format.

| Format | Built for | What you get |
|---|---|---|
| `property_graph` | Graph APIs, RAG, general use | JSON: `meta` `schema` `entities` `relations` `proposed_extensions`. `meta.contract` and `meta.contract_version` name the shape ([pinned example](../tests/fixtures/property_graph/example.json)). Since 1.1 each `schema.entity_types[]` also has `auto_ontology_mcp: {table, columns}`, the table and column names the same input gets in auto-ontology-mcp. Since 1.2 each `held[]` relation names both ends: `source_name`, `target_name`, `source_type`, `target_type`, and `source_id` / `target_id` when that end is in `entities`. Since 1.3 an entity or relation the source corrected or withdrew has `status` (`superseded` or `retracted`) and, when withdrawn, `retracted_reason`; a current fact has neither. Since 1.4 a relation type with more than two ends lists them in `schema.relation_types[].roles` (`name`, `type`, `required`, `multivalued`, `min`, `max`), and each of its facts names its entities in `relations[].roles`, one id or a list of ids per role, while `source_id` and `target_id` stay the first two roles. A LinkML `represents_relationship` class with three or more `relational_role` slots, or a table row of such a relation, gives these facts; other formats write each one as a node with one relation per role and say so in `meta.warnings` and the loss report. Since 1.5 every entity has `by`, who chose its type, in Meta Ontology Lean's actor syntax (MOL-132): `ai:<model>` (the first model of its lineage) when a model did, even when its quote passed the verifier, and `source` when the table, SQL, RDF `rdf:type`, graph label or user schema did. An entity merged from several parts is `source` when one of them was. When a model typed one entity or more, `meta.entity_typed_by` counts both (`{"ai": 3, "source": 0}`) and `meta.warnings` says once that MOL tests a mapping with these cases but never grounds a match on them |
| `json_ld` | Semantic Web, RDF triple stores (`--base-iri` sets the namespace) | JSON: `@context` `meta` `schema` `@graph` |
| `turtle` | RDF triple stores, SPARQL endpoints (`--base-iri` sets the namespace) | Turtle text: an `oa:ExtractionRun` node for the run, one subject per entity, current relations as predicates and as `rdf:Statement`s, and superseded or retracted relations as `rdf:Statement`s only, with `oa:factStatus`, because RDF reads a triple asserted on its own as current. Every source location is an `oa:locator` value and every verified quote an `oa:evidence` value, on entities and statements alike |
| `neo4j_csv` | `neo4j-admin database import full` | `nodes.csv` (`id:ID`, `:LABEL`, typed properties) and `relationships.csv` (`:START_ID`, `:END_ID`, `:TYPE`), each ending in `locators` and `evidences` columns (JSON lists of every source location and quote), plus `meta.json` with the run's meta and `schema.ogs.json`, the schema as a [Neo4j Ontology Graph Specification](https://neo4j.com/docs/ontology-graph-spec/) 3.0.0 model: labels with their parents as implied labels, relationship types with their properties, property types, keys, `must_exist`, `unique`, `pattern`, `one_of` and the relationship counts of a cardinality. What Neo4j has no field for (relation inheritance, `disjoint_with`, `same_as`, units, the other rules) goes under `extensions.custom.ontology_anything`, so `--schema` reads the file back as the same schema. `schema my.linkml.yaml --ogs` writes the same model from any schema, without data. `schema my.ttl --ogs --warnings lost.md` also writes, as ohi.dev does, every rule Neo4j has no field for under "Not imported into Neo4j OGS", one line per kind with each item named, so `meta-ontology conversion` finds a warning for every lost rule. With `-o DIR` the CLI writes the files and logs the import command. |
| `graphml` | Gephi, yEd, Cytoscape, NetworkX | GraphML XML with declared keys, run metadata on the graph. Nodes and edges carry `locators` and `evidences` keys (JSON lists) next to the first `locator` and `evidence` |
| `mermaid` | Diagrams in Markdown, GitHub, docs | `graph LR` text with `%%` metadata lines and a `%% provenance.<node or edge>: page 3; page 9` line per fact (quotes are left out) |
| `auto_ontology_mcp` | [auto-ontology-mcp](https://github.com/gogoymh/auto-ontology-mcp) knowledge stores | JSON: `meta` `source` `entities` `records` `concepts` `passages` `glossary` |

### Lineage and source tags

Every entity and relation, in every format, says where it came from and what let it through:

| Field | What it holds |
|---|---|
| `source_blake3` | BLAKE3 hash of the input bytes |
| `strategy` | The algorithm that found the fact |
| `models` | Every model the fact's part of the input was sent to (`deterministic` when no model was called) |
| `accepted_by` | The check that kept it: `symbolic_parser`, `exact_quote_verifier`, `fuzzy_quote_verifier`, `vision_model`, `media_model`, `decision_model`, `unchecked`, or `plugin:<name>` |

It is `lineage` in `property_graph` and `json_ld`, `oa:source_blake3` / `oa:strategy` / `oa:model` / `oa:accepted_by` in `turtle`, extra columns in `neo4j_csv`, extra keys in `graphml`, `%% lineage.` comments in `mermaid`, and a `_note` on each `auto_ontology_mcp` record plus a Lineage section in each concept. All of it is additive: readers of the old output keep working.

A fact merged from page 3 and page 9 keeps both pages in every format, and so does each relation:

| Format | Every source location | Every verified quote |
|---|---|---|
| `property_graph`, `json_ld` | `provenance[]` | `provenance[].evidence` |
| `turtle` | `oa:locator` (one value each) | `oa:evidence` (one value each) |
| `neo4j_csv` | `locators` column | `evidences` column |
| `graphml` | `locators` key | `evidences` key |
| `mermaid` | `%% provenance.` comment | not carried |
| `auto_ontology_mcp` | first one only (`_locator` is one string by contract) | first one only |

What a format cannot carry is counted, not guessed. `--loss-report` prints a JSON report to stderr and leaves the output as it is; over HTTP and gRPC, `"loss_report": true` in the options puts it in `meta.loss_report` (an HTTP text format then answers with its JSON envelope). The report reads the output back fact by fact and gives `kept` of `total` for `provenance_locators`, `provenance_evidence`, `temporal` and `inheritance`, with a `losses[]` item for each shortfall:

```bash
ontology-anything extract examples/team.csv --offline -f mermaid --loss-report > team.mmd
# {"format":"mermaid","lossless":false,"provenance_locators":{"kept":17,"total":17},
#  "provenance_evidence":{"kept":0,"total":17},"losses":[{"feature":"provenance_evidence","count":17,...}],...}
```

A claim counts only what the format's own readers read (checked by Meta Ontology Lean's `meta-ontology oa-loss`, MOL-122, meta-ontology-lean `bb1b0c3f`). `fact_status` counts a superseded or retracted fact as kept only when the output does not also assert it as current, so a plain Turtle triple or JSON-LD edge beside its `rdf:Statement` is reported lost. The run's `meta` never counts as a rule. A rule kept only in a block this engine alone reads back (`extensions.custom.ontology_anything` of `schema.ogs.json`, the JSON-LD `schema` literal) is a `losses[]` item with `info` severity whose reason names the block, not a preserved feature; a rule the output does not carry at all is a `warning`.

For `neo4j_csv` the report also has an `ogs` section. For each schema feature (entity and relation types, properties, relation properties, keys, `required`, enums, units, inheritance, cardinality, rules and so on) it gives `kept` of `total`, read back from `schema.ogs.json`, and `native`: how many of them sit in Neo4j's own fields rather than only in `extensions.custom.ontology_anything`, which Neo4j itself does not read.

Without the flag, the output bytes and the cache key are the same as before.

`--source-tag key=value` (repeat it for more, or `"source_tags": {...}` in HTTP and gRPC options) labels the input, for example `--source-tag kind=web --source-tag trust=low`. The tags come back unchanged in `meta.source_tags` and in each format's run metadata, including `source.tags` for auto-ontology-mcp. The engine never reads them, so they never change what is extracted: weighing sources against each other is the store's job.

Common types are linked to [schema.org](https://schema.org) from a built-in table with no model call (`Person` is `https://schema.org/Person`, `WORKS_FOR` is `https://schema.org/worksFor`). An `iri` you set in the schema always wins. Each `iri` in the output schema says where it came from: `"iri_source": "user"` for one you wrote, `"builtin"` for a guess from the table, so two groups that use the same name for different things can tell a declared mapping from a guess. JSON-LD declares every type and relation under your own vocabulary (`<base>vocab:`) and puts subclass, domain and range there; the public term is joined by one `owl:equivalentClass` / `owl:equivalentProperty` line and never gets a rule schema.org did not state.

Text formats come back raw from the CLI and from HTTP sync calls (`text/turtle`, `application/graphml+xml`, `text/vnd.mermaid`). Async jobs and gRPC return them in a JSON envelope (`format`, `media_type`, `meta`, `content`; `files` for `neo4j_csv`), so results stay one type everywhere. Ids in the graph formats are hashes of type and key, the same in every document.

Sample input for the outputs below:

```text
Alex Chen (CTO) architected the Rust-based Ontology Engine v1, and the Core Platform Team
took ownership of the end-to-end multimodal pipeline powered by OpenRouter.
```

<details>
<summary><strong><code>property_graph</code></strong> example</summary>

```json
{
  "meta": {
    "contract": "ontology-anything-property-graph",
    "contract_version": "1.5",
    "input_modality": "text",
    "schema_mode": "hybrid",
    "extraction_strategy": "grounded_v17",
    "cache_hit": false,
    "provider": "openrouter",
    "model_used": "google/gemini-2.5-flash-lite",
    "elapsed_ms": 380,
    "ai_calls": 1,
    "route": "small",
    "warnings": ["entities typed by a model carry by: ai:<model>: Meta Ontology Lean (MOL-132) uses them as cases but never as the ground of a match; one human decision in decisions/ settles the mapping"],
    "entity_typed_by": { "ai": 3, "source": 0 }
  },
  "schema": {
    "entity_types": [
      { "name": "Person", "iri": "https://schema.org/Person", "iri_source": "builtin", "keys": ["name"], "properties": { "name": { "type": "string", "required": true } },
        "auto_ontology_mcp": { "table": "persons", "columns": { "name": "name" } } }
    ],
    "relation_types": [{ "name": "DESIGNS", "source": "Person", "target": "Project" }],
    "constraints": []
  },
  "entities": [
    {
      "id": "ent_1",
      "type": "Person",
      "properties": { "name": "Alex Chen", "role": "CTO" },
      "provenance": [
        { "modality": "text", "chunk_id": 0, "char_start": 0, "char_end": 165 }
      ],
      "by": "ai:google/gemini-2.5-flash-lite"
    },
    {
      "id": "ent_2",
      "type": "Project",
      "properties": { "name": "Ontology Engine", "language": "Rust", "status": "active" },
      "provenance": [
        { "modality": "text", "chunk_id": 0, "char_start": 0, "char_end": 165 }
      ],
      "by": "ai:google/gemini-2.5-flash-lite"
    },
    {
      "id": "ent_3",
      "type": "Organization",
      "properties": { "name": "Core Platform Team", "kind": "engineering" },
      "provenance": [
        { "modality": "text", "chunk_id": 0, "char_start": 0, "char_end": 165 }
      ],
      "by": "ai:google/gemini-2.5-flash-lite"
    }
  ],
  "relations": [
    {
      "id": "rel_1",
      "type": "DESIGNS",
      "source_id": "ent_1",
      "target_id": "ent_2",
      "properties": {},
      "provenance": [
        { "modality": "text", "chunk_id": 0, "char_start": 0, "char_end": 165 }
      ]
    },
    {
      "id": "rel_2",
      "type": "OWNED_BY",
      "source_id": "ent_2",
      "target_id": "ent_3",
      "properties": {},
      "provenance": [
        { "modality": "text", "chunk_id": 0, "char_start": 0, "char_end": 165 }
      ]
    }
  ],
  "proposed_extensions": {
    "entity_types": [
      {
        "name": "ExternalService",
        "description": "External AI model router",
        "suggested_entities": [{ "name": "OpenRouter" }]
      }
    ],
    "relation_types": [
      { "name": "USES_SERVICE", "source": "Project", "target": "ExternalService" }
    ]
  },
  "held": [
    {
      "kind": "relation",
      "type": "OWNED_BY",
      "name": "OpenRouter Adapter -> Core Platform Team",
      "reason": "schema_violation",
      "source_name": "OpenRouter Adapter",
      "source_type": "ExternalService",
      "target_id": "ent_3",
      "target_name": "Core Platform Team",
      "target_type": "Organization",
      "provenance": { "modality": "text", "chunk_id": 0, "evidence": "the OpenRouter Adapter, owned by the Core Platform Team", "verified": true }
    }
  ]
}
```

</details>

<details>
<summary><strong><code>json_ld</code></strong> example</summary>

Every key maps to an IRI through `@context`, so an RDF parser keeps every value and quote. Entity IRIs are `<base>entity/<type>_<hash of type and key>`: the same company gets the same IRI in every document. Each relation is also an `rdf:Statement` that carries its quote and confidence (a superseded or retracted relation is only that statement, with `fact_status`, and no direct edge), and the schema is declared as `rdfs:Class` / `owl:ObjectProperty` / `owl:DatatypeProperty` with domain and range, all under your own vocabulary. Facts read the public term (`"@type": "Person"` is `schema:Person`), which the class joins with one `owl:equivalentClass` line.

```json
{
  "@context": {
    "@vocab": "https://kg.example.com/vocab#",
    "Person": "https://schema.org/Person",
    "Project": "https://kg.example.com/vocab#Project",
    "leads": { "@id": "https://kg.example.com/vocab#leads", "@type": "@id" },
    "rdf": "http://www.w3.org/1999/02/22-rdf-syntax-ns#",
    "rdfs": "http://www.w3.org/2000/01/rdf-schema#",
    "owl": "http://www.w3.org/2002/07/owl#",
    "xsd": "http://www.w3.org/2001/XMLSchema#"
  },
  "meta": { "extraction_strategy": "grounded_v17", "schema_mode": "hybrid", "ai_calls": 0, "route": "deterministic" },
  "@graph": [
    {
      "@id": "https://kg.example.com/entity/person_30b089fe0016",
      "@type": "Person",
      "name": "Alex Chen",
      "role": "CTO",
      "leads": [{ "@id": "https://kg.example.com/entity/project_77f7d7a58fac" }],
      "provenance": [{ "modality": "text", "char_start": 42, "char_end": 51, "evidence": "Alex Chen", "verified": true }]
    },
    {
      "@id": "https://kg.example.com/relation/rel_1",
      "@type": "rdf:Statement",
      "rdf:subject": { "@id": "https://kg.example.com/entity/person_30b089fe0016" },
      "rdf:predicate": { "@id": "https://kg.example.com/vocab#leads" },
      "rdf:object": { "@id": "https://kg.example.com/entity/project_77f7d7a58fac" },
      "evidence": "Alex Chen | Ontology Engine",
      "confidence": 1.0
    },
    {
      "@id": "https://kg.example.com/vocab#Person",
      "@type": ["rdfs:Class", "owl:Class"],
      "owl:equivalentClass": [{ "@id": "https://schema.org/Person" }]
    },
    {
      "@id": "https://kg.example.com/vocab#leads",
      "@type": ["rdf:Property", "owl:ObjectProperty"],
      "rdfs:domain": { "@id": "https://kg.example.com/vocab#Person" },
      "rdfs:range": { "@id": "https://kg.example.com/vocab#Project" }
    }
  ]
}
```

</details>

<details>
<summary><strong><code>auto_ontology_mcp</code></strong> example</summary>

```json
{
  "meta": {
    "input_modality": "text",
    "schema_mode": "hybrid",
    "extraction_strategy": "grounded_v17",
    "cache_hit": false,
    "provider": "openrouter",
    "model_used": "google/gemini-2.5-flash-lite",
    "elapsed_ms": 380,
    "ai_calls": 1,
    "route": "small",
    "contract": "auto-ontology-mcp",
    "contract_version": "1.6"
  },
  "source": {
    "title": "Architecture Review Note",
    "kind": "text",
    "author": "Alex Chen"
  },
  "entities": [
    {
      "name": "Person",
      "table": "persons",
      "description": "Team member or stakeholder mentioned in the source",
      "keys": ["name"],
      "columns": [
        { "name": "name", "type": "text", "display_name": "Name", "required": true },
        { "name": "role", "type": "text", "display_name": "Role", "required": false }
      ]
    }
  ],
  "records": [
    {
      "entity": "Person",
      "on_conflict": "update",
      "create_missing_refs": true,
      "records": [
        {
          "name": "Alex Chen",
          "role": "CTO",
          "_locator": "chars 0-165",
          "_evidence": "Alex Chen (CTO) architected the Rust-based Ontology Engine v1."
        }
      ]
    }
  ],
  "concepts": [
    {
      "name": "Alex Chen",
      "description": "Alex Chen (Person)",
      "locator": "chars 0-165",
      "evidence": "Alex Chen (CTO) architected the Rust-based Ontology Engine v1.",
      "relations": [
        {
          "relation": "designs",
          "target": "Ontology Engine",
          "description": "designs -> Ontology Engine"
        }
      ]
    }
  ],
  "passages": [],
  "glossary": []
}
```

</details>

`define_entity.ontology.constraints` of an entity type also holds the rules of the relation types that start from it (`reflexive`, `irreflexive`, `asymmetric`, `property_chain`, `symmetric`, `transitive`, `inverse_of`) and one `{"kind": "relation_type", "target": "<relation>", "params": {...}}` entry for each such relation type that declares an `iri`, `same_as`, `subclass_of` or `disjoint_with`. Reading the output back with `--schema` restores them. `meta.warnings` and `--loss-report` count as lost only what rides on a relation type from any type (`*`).
