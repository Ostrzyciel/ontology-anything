---
name: ontology-anything
description: Turn a document, table, image, audio clip or video into a verified ontology (typed entities and relations, each with provenance) using the `ontology-anything` CLI. Use when the user wants a knowledge graph, entities and relations, structured facts, or agent memory built from a file.
---

# ontology-anything

`ontology-anything extract` reads a file, folder or URL and prints an ontology as JSON.
Every entity and relation carries provenance (character offsets, PDF page, slide, sheet
and cell range, frame index or timestamp), and the engine keeps a fact only when it
finds the evidence in the source.

## Before you start

Run `ontology-anything doctor`. Fix every `✗` line. A `!` line only turns off part of
the engine (no API key and no local model server means tables only, no `ffmpeg` means
no video).

## Extract

```bash
ontology-anything extract notes.md                                # induce a schema
ontology-anything extract notes.md --base-url http://localhost:11434/v1 --model llama3.1  # local Ollama: no key, nothing leaves the machine
ontology-anything extract notes.md --schema schema.json           # hybrid: your schema plus suggestions
ontology-anything extract notes.md --schema schema.json -m strict # only your schema
ontology-anything extract table.csv --offline                     # no model, no network: schema from the columns
ontology-anything extract table.csv --schema schema.json --offline  # no model, no network
ontology-anything extract table.csv --schema shop.txt --offline   # schema written as plain English sentences
ontology-anything schema shop.txt                                 # print the schema it reads; exit 1 lists every problem by line
ontology-anything extract meeting.mp4 -f auto_ontology_mcp --title "Weekly sync" -o sync.json
ontology-anything extract report.pdf                              # also DOCX, PPTX, XLSX, DOC, PPT, XLS, MSG, HWP, HWPX, EPUB, EML
ontology-anything extract inbox/ -o inbox.jsonl                   # every supported file in a folder
ontology-anything extract inbox/ --merge -f turtle -o inbox.ttl   # merge folder files into one unified graph
ontology-anything extract repo.tar.gz --offline                   # archives, SQLite, code, chats, calendars, contacts, maps: no model
ontology-anything extract people.ttl --offline                    # Turtle, N-Triples, N-Quads, JSON-LD, RDF/XML: triples, no model
ontology-anything extract graph.graphml --offline                 # GraphML, GEXF, GML, DOT, Mermaid, Neo4j CSV, node-link/Cytoscape JSON: nodes and edges, no model
ontology-anything extract orders.csv.gz --offline                 # .gz/.zst/.bz2/.xz: read as the file inside
ontology-anything extract orders.parquet --offline                # Parquet, Avro, Arrow/Feather: nested columns as a tree, no model
ontology-anything extract query.txt --offline                     # pasted mysql>/psql output, ASCII box, Org, reST, fixed-width tables: no model
ontology-anything extract cut.xlsx --offline --reject-damaged     # refuse a truncated file instead of reading its start
ontology-anything extract photos/ --offline --merge --no-location # EXIF, ID3, MP4 tags: no model, no GPS
ontology-anything extract notes.md -f turtle -o notes.ttl         # or neo4j_csv, graphml, mermaid
ontology-anything extract notes.md --known-entities known.yaml -f auto_ontology_mcp
ontology-anything extract https://example.com/q4.xlsx --offline   # download, then extract
```

- Input: text, Markdown, CSV, TSV, JSON, JSONL, YAML, XML, TOML, HTML, PDF, DOCX, PPTX, XLSX, DOC, PPT, XLS, MSG, HWP, HWPX, ODT, ODS, ODP, RTF, EPUB, EML, MBOX, ZIP, TAR, TAR.GZ, single GZ/ZST/BZ2/XZ files, SQLite 3, SQL, RSS/Atom, BibTeX, SRT, WebVTT, SBV, server logs (Apache/nginx access, syslog, logfmt), Obsidian notes, Parquet, Avro, Arrow/Feather (`.arrow`, `.feather`, `.arrows`), PNG, JPEG, WebP, GIF, BMP, TIFF, WAV, MP3, OGG, MP4 and more, in UTF-8, UTF-16 or legacy encodings (CP949, EUC-JP, Shift_JIS, GBK, Big5, KOI8-R/U, Windows-874 and Windows-1250 to 1258 are detected; `--encoding windows-1251` forces one, and `meta.source_encoding` names it). Use `-` to read stdin, and `--content-type` when the extension is missing.
- Read with zero model calls, so `--offline` works without `--schema`: tables (CSV, TSV, JSON arrays, JSONL, YAML, Parquet, Avro, Arrow/Feather, XLSX, XLS, ODS sheets; the schema is induced from the columns, repeated short values become their own entities, and foreign keys between sheets or archived files become relations), SQLite 3 databases (`.sqlite`, `.db`), SQL scripts (`.sql`), source code (Python, JavaScript, TypeScript, Rust, Go, Java, C, C++, C#, Kotlin, Swift: modules, classes, functions, `CALLS`, `IMPORTS`), chat exports (Slack, Discord, Telegram, KakaoTalk including macOS CSV, WhatsApp: speakers, messages, replies, threads), subtitles and meeting transcripts (SRT, WebVTT, YouTube SBV: speakers, utterances and each cue's `start_ms` / `end_ms`), server logs (Apache/nginx access logs: requests, clients, users, endpoints; syslog RFC 3164/5424: log entries, processes, hosts; logfmt rows read as a table; every fact cites its file, `line` and the log's `timestamp`, and secrets in the lines become `REDACTED`), Obsidian notes (Markdown with frontmatter or `[[wikilinks]]`, alone, in a folder or a ZIP: `Note` entities with `aliases` and `tags`, `LINKS_TO` for `[[Note]]`, `[[Note|alias]]`, `[[Note#Heading]]`, `![[Embed]]` and `[text](Note.md)`, each citing its `line` and `section`, and one passage per heading section; links resolve across the notes like Obsidian, and links to missing notes are counted in `meta.warnings`), e-mail (`.eml`, Outlook `.msg`, MBOX: people, messages, replies and attachments, each person citing their `From`/`To`/`Cc` header line; attachments such as `deal.eml/orders.csv` are read as files of their own, and the body is skipped offline), RSS 2.0 / Atom feeds, BibTeX (`.bib`), ICS (`VEVENT`, `VTODO`), vCard, GeoJSON, GPX, KML, the code cells of `.ipynb` notebooks, and the embedded tags of photos, audio and video (EXIF with GPS, PNG text, ID3, FLAC and Ogg Vorbis comments, MP4/MOV/M4A `mvhd`, `ilst` and QuickTime keys, WAV INFO: `Photo`, `Recording` or `Video` linked to its `Device` by `CAPTURED_WITH`, `Place` by `CAPTURED_AT`, `Person` by `CREATED_BY`, `Album` by `PART_OF` and `Genre` by `HAS_GENRE`, each fact citing its tag as `pointer`, such as `exif:IFD0/Model` or `id3:TPE1`; a media file with no tags gives an empty result and a warning; `--no-location` / `options.no_location` drops every position and place). ZIP, TAR and TAR.GZ archives are unpacked in memory (at most 10,000 entries, 512 MB, 3 levels; bombs and `../` paths are skipped) and each file inside is read as if uploaded alone. Single compressed files (`.gz`, `.zst`, `.bz2`, `.xz`, such as `orders.csv.gz` or `events.jsonl.zst`) are decompressed in memory under the same limits and read as the file inside them, with the same lines and offsets as the plain file.
- An image whose file name says it is a diagram (`architecture.png`, `org-chart.jpg`, `flowchart.webp`, `조직도.png`) is read with its arrows and lines as relations.
- A folder prints JSON Lines: `{"file": ..., "ontology": ...}` per file, or `{"file": ..., "error": ...}`. Pass `--merge` to combine every file in the folder into one unified ontology with cross-file entity linking (matching by name, alias, email, DOI, UID or schema keys) in any `-f` format. With `--merge`, table files (CSV, TSV, Excel, JSON arrays) are read together like a ZIP, so foreign keys link rows between tables across files (`orders.customer_id` -> `customers`); key values with no matching row are counted in `meta.warnings`. It skips hidden files and unknown types.
- Document provenance adds `page`, `slide`, `sheet`, `cell_range`, `paragraph`, `chapter` or `section`; code, chats and other files add `file`, `line`, `cell`, `timestamp`, `thread` or `pointer`. Quote it when you cite a fact.
- `-f, --format`: `property_graph` (default), `json_ld`, `turtle`, `neo4j_csv`, `graphml`, `mermaid`, or `auto_ontology_mcp`. Turtle, GraphML and Mermaid print raw text; `neo4j_csv -o DIR` writes `nodes.csv`, `relationships.csv` and `meta.json` for `neo4j-admin database import full`, plus `schema.ogs.json`, the schema as a Neo4j Ontology Graph Specification 3.0.0 model. `ontology-anything schema FILE --ogs` prints that model for any schema.
- `--type-entities` (needs `--schema`): types a given entity list (`{"entities":[{key, name, description}]}`, a JSON array or JSON Lines) into the schema's classes instead of extracting facts: one `property_graph` entity per key and class, keyed by `key`, for Meta Ontology Lean's cases. Answers naming an unknown class or two disjoint classes go back to the model once, then are dropped; `meta.entity_typing` counts sent, typed, empty, sent back and dropped. `--batch-size N` (default 45). HTTP and gRPC: `"entity_typing": {"batch_size": 45}` in the options.
- `--known-entities FILE`: JSON or YAML list of entities the user's store already has, `[{type, name, aliases, keys}]`. A matching entity comes back under that name, key and id. HTTP and gRPC take the same list as `"known_entities"` in the options. An auto-ontology-mcp `export_ontology(known_entities=true)` file works as it is; its `retired_entities` never match as current entities.
- `--schema` also accepts a schema exported from auto-ontology-mcp (`export_ontology`, or a list of `define_entity` objects), and an ontology or database schema as it is: Turtle, N-Triples, RDF/XML (`.owl`, `.rdf`), JSON-LD, OWL/XML (`.owx`), OWL Functional Syntax (`.ofn`), Manchester OWL Syntax (`.omn`), SQL DDL (`.sql`: tables, columns, `PRIMARY KEY`, `FOREIGN KEY`, `CHECK ... IN`, `INHERITS`) or JSON Schema (`$defs`, `$ref`, `allOf`, `enum`, `x-key`). JSON Schema `minLength`, `maxLength`, `exclusiveMinimum`, `exclusiveMaximum` and `format` `email`, `uri` or `url` are read as `range` and `pattern`. SHACL shapes in Turtle or JSON-LD load too: `sh:NodeShape` with `sh:targetClass`, and per `sh:property` block `sh:datatype` (type), `sh:class` / `sh:node` (relation), `sh:minCount` (required), `sh:maxCount 1` (one value or `many_to_one`), `sh:in` (enum), `sh:pattern` + `sh:flags`, and `sh:minInclusive` / `sh:maxInclusive` / `sh:minExclusive` / `sh:maxExclusive` / `sh:minLength` / `sh:maxLength` (range), `sh:lessThan` / `sh:lessThanOrEquals` (`less_than`), and `sh:qualifiedValueShape [ sh:class C ]` with qualified counts (`relation_count` with `class`). Turtle and JSON-LD output write those rules back as shapes, so an external SHACL validator can check the result. A LinkML schema (classes, `is_a`, `mixins`, slots with ranges, `slot_usage`, enums) and a Neo4j OGS model are read too. The format is read from the content. `--schema ohi:w3c/prov-o@2013` downloads an ontology from the ohi.dev catalog instead of reading a file (`#linkml-yaml`, `#shacl-turtle` and the other formats pick one), checks its SHA-256 and caches it, so only the first run needs the full download. Rules the schema cannot hold are printed as `warning:` lines and kept in `meta.warnings`.
- `-m, --mode`: `strict`, `hybrid` (default with `--schema`), `auto` (default without), `open` (the schema file is read but withheld: facts as the source states them, to compare with a `strict` run).
- `--check-direction` (strict only): reads the input once more with every relation type's ends hidden, so a relation the schema writes backwards (`TAKES: Medication -> Patient`) shows up in `held` as `schema_violation` with `detail.check: "direction"`, even when the first read bent the fact to fit. Doubles model calls; the first read's facts are unchanged. HTTP and gRPC take `"check_direction": true`.
- `--verification-level`: layered evidence and logic verification (`l0`, `l1`, `l2`, `l3`, `l4`). `l3` requires corroboration across at least two independent sources (works across multi-part documents, archives, and `--merge` folders); `l4` enforces logical and schema constraints on both entities and relations.
- `--verification-policy`: how `--verification-level` handles failing facts (`warn`, `hold` default, `reject`).
- `--execution-mode`: rule/model/verification routing mode (`fast`, `economical`, `balanced`, `verified`).
- `--offline`: Rust parses CSV, TSV, JSON, JSONL, YAML, TOML, XML, HTML and Markdown tables, XLSX/XLS/ODS sheets, and DOCX/DOC/PPTX/HWP/HWPX/ODT/ODP/RTF tables with zero model calls, with or without `--schema`. Nested JSON, YAML, TOML and XML documents (API responses, `docker-compose.yml`, config files, XML exports) work with `--offline` too: every object becomes an entity typed by its key (`employees` -> `Employee`), nested objects become `HAS_<KEY>` relations, values that name another object become references (`manager: "Alice"` -> `MANAGER`), and each fact carries its JSON Pointer or XML path; with `--schema`, `strict` holds what does not fit and `hybrid` proposes it. Total, subtotal, average and footnote rows of a table are left out with a warning that names their lines, and numbers written as `1,200,000`, `$1,234.56`, `12.5%` or `(20)` become numbers with the currency or `%` as their `unit`. A physical unit in a header (`Weight (g)`, `길이(cm)`), a title (`(단위: g)`) or the cells (`1.5 t`, `300 kg`) becomes the induced property's `unit`, and the column is converted to it (the header's or title's unit, else the one the cells write most); a column that mixes dimensions stays text. Text tables pasted as plain text read the same way, with or without `--schema`, in `.txt`, `.md`, `.rst`, `.org`, files without an extension, e-mail bodies and converted documents: MySQL and ASCII box output (`+---+`), psql output (`---+---`), Org (`|---+---|`), GFM without outer pipes (`a | b` over `---|---`), reST simple (`===  ===`) and grid (`+===+`) tables, and fixed-width columns aligned with spaces; each cell cites its own line and character offsets, `mysql>` prompts, borders and `2 rows in set` / `(2 rows)` footers are no records, and `meta.warnings` names the shapes read and the lines skipped (aligned paragraphs, indented code, logs and CSV are never read as text tables). Tables inside documents (HTML, DOCX, DOC, PDF, PPTX, HWP, HWPX, ODT, RTF, EPUB) read the same way without `--schema`: each table is carved out of the text, named after the heading or `<caption>` above it, linked to the document's other tables by foreign key, and cites its page, paragraph, slide or character offsets. Titles and paragraphs next to a table are skipped with a warning that counts their characters; prose with no table and no `--schema` fails with an error that says so. Without `--offline`, tables and nested JSON, YAML, TOML and XML documents are still read without a model, with or without `--schema` and on the CLI and the server alike (`meta.ai_calls` 0, `route` deterministic); in archives, `--merge` folders and e-mails with attachments, structured files and attachments are read without a model while prose parts go to the model. `--read-tables-with-model` (`"read_tables_with_model": true` over HTTP and gRPC) sends tables and nested documents to the model, and a model that cannot be reached then falls back to the model-free reading and says so in `meta.warnings`. Prose beside a table in one document still goes to the model.
- Merged cells and two-row headers read with zero model calls: HTML `rowspan`/`colspan`, DOCX `gridSpan`/`vMerge`, XLSX and XLS merged ranges and ODS/ODT spanned cells repeat their value in every cell they cover, and each copy cites the merged cell. A header written over two or three rows (`2023` over `매출`, `이익`) becomes one header (`2023 매출`), and a leading group column written once per group (`영업부` then blanks) fills down only when every blank row has values to its right; `meta.warnings` gives the counts.
- A truncated file (an XLSX, DOCX or ZIP without its central directory, a `.gz`/`.zst`/`.bz2`/`.xz` without its end) is read up to its last complete record; `meta.warnings` names the file, the cause and the byte where it ends, and no half row becomes a fact. `--reject-damaged` (HTTP/gRPC `"reject_damaged": true`) refuses it with that cause instead.
- `meta.warnings` from a JSON or JSONL input name what the lenient reader repaired, as counts and line numbers, never values: `jsonl: N broken or cut-off lines skipped (line ...)` (those lines are missing from the result), `the document is cut off at line N` (only records finished before the cut are facts), `NaN or Infinity values read as null`, and `duplicate key overwritten` (the last value is kept and quoted); any of them sets `meta.partial`.
- RDF data (`.ttl`, `.trig`, `.nt`, `.nq`, `.jsonld`, `.rdf`, `.owl`, or the same content under any name) is read as triples with zero model calls, so `--offline` needs no `--schema`: a typed IRI becomes an entity of its class (named by `rdfs:label`, `skos:prefLabel`, `foaf:name` or `schema:name`, keeping its `iri`), literals become typed properties, IRI values become relations (`foaf:knows` -> `KNOWS`), and classes in the same file become the schema. Each fact cites its line, JSON Pointer or XML element path, with the named graph as `section`; a broken statement is skipped and named by line in `meta.warnings`. This engine's own `-f turtle` and `-f json_ld` output reads back to the same graph.
- `--model`: override the model, e.g. `google/gemini-2.5-flash` on OpenRouter or `llama3.1` on a local server. Without it, `text_model` from the config is used.
- `--base-url URL`: use an OpenAI-compatible server (Ollama `http://localhost:11434/v1`, vLLM, LM Studio) as provider `local`. No API key needed and no data goes to the cloud, so prefer it for confidential files when the user runs one. Without `--model`, the first model the server lists is used.
- `--provider NAME`: pick `openrouter` or a `[[providers]]` entry from the config (`"provider": {"name": ...}` over HTTP and gRPC). `doctor` shows whether each one answers. On a server, `"provider": {"name": "offline"}` (or `default_provider = "offline"`) is `--offline`: no model call, in a request, an async job or gRPC.
- `--pin-models`: keep the benchmark backbone (`google/gemini-3-flash-preview` + `typesafe/jev-1.14`) for reproducible runs; ignores `--model`.
- `--strategy`: extraction strategy, `grounded_v17` by default (see below). Also takes the path to your own algorithm script (`--strategy ./my_algo.py`); `ontology-anything strategies` lists every name.

A schema file is JSON or YAML, or plain English sentences in a `.txt` file, read with no model
(`A Customer has a name and an email (key).`, `An Order is placed by one Customer.`, `A VIP is a kind
of Customer.`; Capitalized words are types, lowercase words properties, a `(…)` note gives the type,
`key`, `required`, `unique`, `in kg` or `one of a, b or c`). An unreadable sentence or two lines that
disagree fail with every problem and its line; run `ontology-anything schema shop.txt` to check one.
The JSON form:

```json
{
  "entity_types": [
    { "name": "Person", "properties": { "name": { "type": "string", "required": true } }, "keys": ["name"] },
    { "name": "Project", "properties": { "name": { "type": "string", "required": true } }, "keys": ["name"] }
  ],
  "relation_types": [{ "name": "LEADS", "source": "Person", "target": "Project" }]
}
```

Any domain works. Properties can carry `type`, `required`, `description`, `enum_values` and `aliases`;
relations can carry `properties`, `cardinality` (`one_to_one`, `one_to_many`, `many_to_one`,
`many_to_many`) and `disjoint_with`; `constraints` take `unique`, `required`, `enum`, `range`,
`pattern`, `less_than` (`params: {other, or_equals}`), `cardinality`, `irreflexive`, `reflexive`,
`self` and `self_rev` (class target, `params: {relation}`), `asymmetric`,
`symmetric`, `transitive`, `inverse_of` (`params: {relation}`), `property_chain`, `relation_count` and
`different_from`. Unless the schema is exactly the benchmark one
(`Person`/`Organization`/`Location` and its nine relations), extraction is schema-driven: the prompt
comes from your schema, values are coerced to the declared types, and facts that still break it are
listed under `held` as `schema_violation`. A held relation names both ends: `source_name`,
`target_name`, `source_type`, `target_type`, and `source_id` / `target_id` when that end is in
`entities`. A value that does not fit its property is held as `kind: property` with
`detail: {property, value, expected, rule}` (`rule`: `type`, `enum`, `range`, `pattern` or `unit`); a
fact held for a missing required property has `detail.missing`.

A number property's `unit` (`kg`, `kilogram`, `킬로그램`, UCUM `[lb_av]`, QUDT
`http://qudt.org/vocab/unit/KiloGM`) is enforced in tables, nested JSON/YAML/TOML/XML and model
replies alike: a value written in another unit of the same dimension (`3 lb`, `1.5 t`, `212 °F`),
or a bare number under a `Weight (g)` header or a `(단위: g)` title, is converted to the declared
unit, and the evidence keeps the text as written. A bare number with no unit around it is taken in
the declared unit. Another dimension (`2 m` for `kg`), another currency (`$5` for `KRW`, never
converted) or a unit not known is held with `rule: unit` and
`detail: {written, unit, expected}`. `meta.warnings` counts conversions and holds per property;
a schema `unit` not known is a warning there and converts nothing.

Rules can also sit next to a property, as in JSON Schema or Pydantic, and compile into `constraints`:
`sku: {type: string, pattern: "^[A-Z]-\\d+$", unique: true}`, `price: {type: number, minimum: 0}`,
`category: {type: string, enum: [tools, toys]}`, `price: number`, and `key: [sku]` or `required: [name]` on a type.

Table headers match properties without a model even when the spelling differs: `Full Name` and
`이름` match `name`, `Job Title` matches `title`, `E-mail` matches `email`, `Start Date` matches
`started`, and `Employer` finds `Company` through `EMPLOYED_BY`. Put the spellings your files use in
a property's `aliases` (`salary: {type: number, aliases: [Gehalt, 연봉]}`; `labels` works too). A
header two properties fit equally is left unmatched, and strict mode lists every column it leaves
out in `meta.warnings` by its name, never its cells.

SQLite row and foreign-key evidence cites the file and table. Ordinary rows retain their positive rowid as `line` when it fits. For `WITHOUT ROWID`, `pointer` contains the ordered primary-key column/value pairs as JSON. Foreign keys match the complete tuple. A NULL component produces no relation. Check `meta.warnings` for missing or ambiguous targets, explicit collations or type conversions the reader cannot compare, and incomplete pages or records. The reader caps extraction at 10,000 rows per table, 50,000 rows per database and 4 MiB per record.

## How facts are found

The default strategy is `grounded_v17`. On the benchmark schema, or with `--pin-models`, it keeps the exact same fixed model backbone as `grounded_v14`, `grounded_v15`, and `grounded_v16` —
`google/gemini-3-flash-preview` for all generative LLM/VLM extraction and TypeSafe
`Jev` (`typesafe/jev-1.14`, via OpenRouter's Decisions API `ModelProvider::decide_structured()` supporting `Choice`, `Noul`, and ordinal `Score`)
for all System One classification/verification decisions.
Rust parses tables (including qualified `<qualifier> <alias>` headers like `office city` and
`hq city`) and plain declarative sentences itself (preserving exact Korean stems, conjunction
clauses, and clause boundaries without greedy cross-comma capture). For audio and video, a non-person
name the two speech hearings spell a few edits apart is kept (`ClaimDesk` / `claim task`), and any
disputed name they spell differently goes to a lightweight transcript-only third hearing: the spelling
it shares with a full-size hearing wins, and with no such majority the name stays in `held`. Residual prose first runs a Jev Discourse Mode Router (`Snippet` zero-call single-line heuristic up to 1,600 chars vs. Jev
`choice` for `Independent` sentence collections and `Coherent` narratives) *before* extraction,
then runs mode-adaptive `google/gemini-3-flash-preview` extraction and Recall Refinement
(two-pass extraction + `closure_v5` + Stage-4 adjudication + 3-View Coherent Consensus + deterministic 3-sentence geographic/nationality closure and pair verifier on
`Coherent`; Korean title/case-particle/parenthetical normalization + Native Korean Few-Shot CoT + Sentence-Local Jev `Choice` Country→Organization reclassification on Hangul `Independent` collections; Dual-View Few-Shot CoT + Entity-First 2-Stage Contrastive relation extraction with Sentence-Local Jev fusion on non-Hangul `Independent` collections with zero cross-sentence links; Translate-and-Align English Gloss + zero-call multilingual hygiene + English-glossed Jev `Score` fusion on `Snippet`), a batched Jev Entity Classifier
(`choice` over schema types + `None` with nested-subspan guards), a batched Jev Relation Verifier
(`noul` probabilities with mode- and type-calibrated thresholds), zero-call graph hygiene
and mention review (merging name variants like `the U.S.` and `United States`, keeping anonymized
initials `A 씨` -> `A`, copying Korean titles/possessives/stacked prefixes and leading person titles
like `Engineer Ingrid Holm` -> `Ingrid Holm` as verbatim aliases, and moving self-loops,
pronoun-only entities, and names that only appear inside a longer extracted name such as `Canada` in
`Liberal Party of Canada` to `held`), and a strict three consecutive sentences grounding gate —
holding unsupported or low-agreement facts (`low_agreement`, `evidence_not_found`) for 0.000%
unsupported facts.

Older strategies (`grounded_v16`, `grounded_v15`, `grounded_v14`, `grounded_v13`, `grounded_v12`, `grounded_v11`, `grounded_v10`, `grounded_v9`, `grounded_v8`, `grounded_v7`, `grounded_v6`, `grounded_v5`, `grounded_v4`, `grounded_v3`, `grounded_v2`, `map_reduce_v1`) are
kept as baselines. Pick one with `--strategy grounded_v16`, or with
`"extraction_strategy": "grounded_v16"` in HTTP or gRPC request options.

## Read the result

- `property_graph`: `entities[]` (`id`, `type`, `properties`, `provenance`) and `relations[]` (`source_id`, `target_id`, `type`). Facts that failed verification are listed under `held` with a reason; report them instead of dropping them.
- `auto_ontology_mcp`: every top-level key is the argument of an auto-ontology-mcp tool (`entities` → `define_entity`, `records` → `add_records`, `concepts` → `save_concept`, `passages` → `save_passages`, `glossary` → `save_glossary`). `meta.contract_version` names the contract version. With `--vault-root ~/vault` (or `AUTO_ONTOLOGY_VAULT` holding the input; HTTP/gRPC `options.vault_root`), a note in the vault carries its vault path as `source.original` with `source.kind: note`, so auto-ontology-mcp's `index_vault` does not index it a second time. The same entity gets the same key and id in every document; storing, merging across documents and SQL are auto-ontology-mcp's job, not this tool's.

- `date` and `datetime` values come out as ISO (`2024-02-04`, `2024-03-05T14:30:00+09:00`; `2024` and `2024-03` stay partial) and only when they are on the calendar. In a table column, `13/02/2024` proves day-first and `02/13/2024` month-first; `04/02/2024` in a column that proves neither, `2024-02-30` and `yesterday` are left out and counted in `meta.warnings` (`Event.day: 1 value(s) not read as date (invalid_date)`).

When you quote a fact to the user, cite its provenance so they can check the source.

## Setup

- Install: `cargo install --git https://github.com/gogoymh/ontology-anything`
- Model calls need `OPENROUTER_API_KEY`. Video needs `ffmpeg` on `PATH`.
- For many files or a long-running service, `ontology-anything serve` starts the HTTP (:8080) and gRPC (:50051) API.
