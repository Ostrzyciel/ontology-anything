//! `ontology-anything`: extract an ontology from a file, or run the HTTP + gRPC server.

use clap::{Parser, Subcommand, ValueEnum};
use std::io::{IsTerminal, Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use ontology_engine::api::grpc::GrpcOntologyService;
use ontology_engine::api::http;
use ontology_engine::api::{OntologyEngine, OutputSink, SharedSink};
use ontology_engine::cli;
use ontology_engine::config::{EngineConfig, ProviderEntry};
use ontology_engine::pipeline::plugin::{looks_like_path, PluginStrategyConfig};
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::{
    AomOnConflict, EntityTypingOptions, ExecutionMode, ExtractionOptions, OutputFormat,
    ProviderOptions, SchemaMode, VerificationLevel, VerificationPolicy,
};
use ontology_engine::serializer::json_bytes::{self, MetaEdit, Summary};

#[derive(Parser)]
#[command(
    name = "ontology-anything",
    version,
    about = "Turn any data into a verified ontology",
    long_about = "Turn text, documents (PDF, Office, EPUB, e-mail), images, audio and video into schema-grounded entities and relations \
                  with provenance for every fact.\n\nRun without a subcommand to start the server."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Extract an ontology from a file, folder or URL and print it as JSON
    Extract(Box<ExtractArgs>),
    /// Run the HTTP (:8080) and gRPC (:50051) server
    Serve,
    /// Check the config, API key, ffmpeg and agent skill
    Doctor {
        /// Print the checks as JSON
        #[arg(long)]
        json: bool,
    },
    /// List the extraction strategies you can pass to `extract --strategy`
    Strategies {
        /// Print the list as JSON
        #[arg(long)]
        json: bool,
    },
    /// List the evidence verifiers you can pass to `extract --verifier`
    Verifiers {
        /// Print the list as JSON
        #[arg(long)]
        json: bool,
    },
    /// Read a schema in any format (plain English sentences included), check it, and print it
    Schema {
        /// Schema file: YAML, JSON, OWL, SQL DDL, GraphQL, LinkML, Neo4j OGS, ... or plain
        /// English sentences, or an ontology from ohi.dev (`ohi:w3c/prov-o@2013`)
        file: PathBuf,
        /// Print YAML instead of JSON
        #[arg(long)]
        yaml: bool,
        /// Print a Neo4j Ontology Graph Specification (OGS 3.0.0) model instead of this
        /// engine's schema
        #[arg(long)]
        ogs: bool,
        /// With --ogs: write what the OGS model cannot express (kept only under
        /// `extensions.custom.ontology_anything`) to this Markdown file, as ohi.dev lists
        /// it under "Not imported", for `meta-ontology conversion --warnings`
        #[arg(long, value_name = "PATH", requires = "ogs")]
        warnings: Option<PathBuf>,
    },
    /// Install or print the agent skill (SKILL.md) for coding agents
    #[command(subcommand)]
    Skill(SkillCmd),
    /// Build an Apache Ossie + EOB ontology (OntologyBench T1) from a data-lake folder
    Ossie {
        /// Data-lake unit folder (CSV, TSV, JSON, JSONL and Parquet files)
        lake: PathBuf,
        /// Unit name, used as the file prefix [default: the folder name]
        #[arg(long)]
        unit: Option<String>,
        /// OntologyBench dataset recorded in the EOB source (bi-bench, fdabench, relbench, kramabench)
        #[arg(long)]
        dataset: Option<String>,
        /// Output folder for <unit>.{semantic_model,ontology,mapping}.yaml
        #[arg(short, long)]
        out: PathBuf,
        /// Log progress to stderr
        #[arg(short, long)]
        verbose: bool,
    },
}

#[derive(Subcommand)]
enum SkillCmd {
    /// Install SKILL.md so coding agents know how to call this tool
    Install {
        /// Target agent [default: ~/.agents/skills plus any detected agents]
        #[arg(long, value_enum, conflicts_with = "dir")]
        agent: Option<AgentTarget>,
        /// Install into the current project's skills folder instead of your home folder
        #[arg(long, conflicts_with = "dir")]
        project: bool,
        /// Custom skills folder (overrides --agent and --project)
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Print SKILL.md to stdout
    Show,
}

#[derive(Clone, Copy, ValueEnum)]
enum AgentTarget {
    /// Claude Code (~/.claude/skills or .claude/skills)
    Claude,
    /// OpenAI Codex (~/.codex/skills or .codex/skills)
    Codex,
    /// Google Antigravity (~/.gemini/config/skills or .agents/skills)
    Antigravity,
    /// xAI Grok (~/.grok/skills or .grok/skills)
    Grok,
    /// Meta Muse (~/.muse/skills or .muse/skills)
    Muse,
    /// Cursor (~/.cursor/skills or .cursor/skills)
    Cursor,
    /// Gemini CLI (~/.gemini/skills or .gemini/skills)
    Gemini,
    /// OpenCode (~/.config/opencode/skills or .opencode/skills)
    Opencode,
    /// GitHub Copilot (~/.copilot/skills or .github/skills)
    Copilot,
    /// Windsurf (~/.codeium/windsurf/skills or .windsurf/skills)
    Windsurf,
    /// Cross-agent Agent Skills standard (~/.agents/skills or .agents/skills)
    Agents,
    /// Every supported agent folder
    All,
}

impl AgentTarget {
    fn to_skill_agent(self) -> Option<cli::SkillAgent> {
        match self {
            AgentTarget::Agents => Some(cli::SkillAgent::Agents),
            AgentTarget::Claude => Some(cli::SkillAgent::Claude),
            AgentTarget::Codex => Some(cli::SkillAgent::Codex),
            AgentTarget::Antigravity => Some(cli::SkillAgent::Antigravity),
            AgentTarget::Grok => Some(cli::SkillAgent::Grok),
            AgentTarget::Muse => Some(cli::SkillAgent::Muse),
            AgentTarget::Cursor => Some(cli::SkillAgent::Cursor),
            AgentTarget::Gemini => Some(cli::SkillAgent::Gemini),
            AgentTarget::Opencode => Some(cli::SkillAgent::Opencode),
            AgentTarget::Copilot => Some(cli::SkillAgent::Copilot),
            AgentTarget::Windsurf => Some(cli::SkillAgent::Windsurf),
            AgentTarget::All => None,
        }
    }
}

#[derive(clap::Args)]
struct ExtractArgs {
    /// Input file, folder (every supported file, JSON Lines out), http(s) URL, or `-` for stdin
    file: PathBuf,
    /// Output format. Text formats (turtle, graphml, mermaid) are written raw;
    /// neo4j_csv writes nodes.csv, relationships.csv, meta.json and schema.ogs.json (the
    /// schema as a Neo4j OGS model) into the `-o` folder
    /// (without `-o`, one JSON object holding the files)
    #[arg(short, long, value_enum, default_value_t = Format::PropertyGraph)]
    format: Format,
    /// Ontology schema: this engine's JSON or YAML, an auto-ontology-mcp export, or an
    /// ontology in Turtle, N-Triples, RDF/XML (.owl/.rdf), JSON-LD, OWL/XML (.owx), OWL
    /// Functional (.ofn), Manchester (.omn), SQL DDL (.sql), JSON Schema, LinkML or a Neo4j
    /// OGS model, told apart by content. `ohi:<namespace>/<name>[@version][#format]` fetches
    /// an ontology from ohi.dev instead. Defaults the mode to `hybrid`
    #[arg(short, long)]
    schema: Option<PathBuf>,
    /// Schema mode [default: hybrid with --schema, auto without]. `open` extracts free of
    /// the schema (for a side-by-side check against `strict`)
    #[arg(short, long, value_enum)]
    mode: Option<Mode>,
    /// Extraction strategy: a registered name (see `ontology-anything strategies`) or the
    /// path to your own algorithm script (`.py`, `.js`, `.rb`, `.sh` or an executable)
    /// [default: grounded_v17, or `[pipeline] default_strategy` from the config]
    #[arg(long)]
    strategy: Option<String>,
    /// Evidence verifier: `exact` (default), `fuzzy`, `off`, or the path to your own
    /// verifier script (`.py`, `.js`, ...). Rejected facts go to `held` with a reason
    #[arg(long)]
    verifier: Option<String>,
    /// Source metadata passed through unchanged to every output format, e.g.
    /// `--source-tag kind=report --source-tag trust=high` (repeatable)
    #[arg(long = "source-tag", value_name = "KEY=VALUE", value_parser = parse_source_tag)]
    source_tags: Vec<(String, String)>,
    /// Model id for the provider, e.g. google/gemini-2.5-flash, or llama3.1 on a local server
    #[arg(long)]
    model: Option<String>,
    /// Model provider to use: `openrouter` or a `[[providers]]` name from the config
    #[arg(long, value_name = "NAME", conflicts_with = "offline")]
    provider: Option<String>,
    /// Address of an OpenAI-compatible model server (Ollama, vLLM, LM Studio), e.g.
    /// http://localhost:11434/v1. No API key needed and nothing goes to OpenRouter. Registers
    /// it as provider `local` (or the `--provider` name) and uses it; without `--model`,
    /// the first model the server lists
    #[arg(long, value_name = "URL", conflicts_with = "offline")]
    base_url: Option<String>,
    /// MIME type, when the file extension is missing or misleading
    #[arg(long)]
    content_type: Option<String>,
    /// Read text input in this encoding instead of detecting it, e.g. windows-1251,
    /// koi8-r, shift_jis, euc-jp, gbk, big5, cp949, windows-1250, iso-8859-1, tis-620.
    /// Without it, a BOM, a declared charset (HTML meta, XML declaration) or detection
    /// decides, and `meta.source_encoding` says which encoding was used
    #[arg(long, value_name = "LABEL")]
    encoding: Option<String>,
    /// Source title (used by auto_ontology_mcp). On a folder without `--merge`, each
    /// file is titled `TITLE: <path relative to the folder>`
    #[arg(long)]
    title: Option<String>,
    /// Source author (used by auto_ontology_mcp)
    #[arg(long)]
    author: Option<String>,
    /// Source URI or URL (used by auto_ontology_mcp for revision deduplication). On a
    /// folder without `--merge`, each file's URI is `URI` plus its path relative to the
    /// folder, with each segment percent-encoded. A trailing slash on `URI` is not
    /// doubled, and a query or fragment stays after the path. A title that still matches
    /// another file's is rewritten, because auto-ontology-mcp also matches a new URI by title
    #[arg(long, value_name = "URI")]
    source_uri: Option<String>,
    /// Your Obsidian vault. A note inside it is written with its path in the vault as
    /// auto_ontology_mcp `source.original` (kind `note`), so auto-ontology-mcp's
    /// `index_vault` does not index it a second time, and its links resolve against the
    /// vault's notes. Without it, `AUTO_ONTOLOGY_VAULT` is used when it holds the input
    #[arg(long, value_name = "DIR")]
    vault_root: Option<PathBuf>,
    /// Conflict policy for auto_ontology_mcp `records[]` batches (`update`, `skip`, `error`, `flag`)
    #[arg(long, value_enum, ignore_case = true)]
    on_conflict: Option<CliOnConflict>,
    /// Whether auto_ontology_mcp `records[]` batches auto-create missing referenced rows (`true` or `false`)
    #[arg(long, value_name = "BOOL")]
    create_missing_refs: Option<bool>,
    /// Shorthand for `--create-missing-refs false`
    #[arg(long, conflicts_with = "create_missing_refs")]
    no_create_missing_refs: bool,
    /// Pin the benchmark models and tuned regimes for reproducible runs (ignores --model)
    #[arg(long)]
    pin_models: bool,
    /// Parse tables only and never call a model; prose beside a table is skipped with a warning.
    /// E-mail (.eml, .msg, mbox) works too: people, messages and replies come from the headers
    /// and each attachment is read like a ZIP entry (`deal.eml/orders.csv`). Photos, audio and
    /// video give what their EXIF, ID3, Vorbis, MP4 or MOV tags say (when, where, with what, by whom)
    #[arg(long)]
    offline: bool,
    /// Send tables and nested documents (CSV, spreadsheets, JSON, YAML, TOML, XML) to
    /// the model. Without it they are read without a model, whatever the provider, with
    /// line, cell, JSON Pointer and XML path sources
    #[arg(long, conflicts_with = "offline")]
    read_tables_with_model: bool,
    /// Leave every position out of photo, audio and video metadata: no GPS coordinates,
    /// `Place` or `CAPTURED_AT` in any output format (a photo's GPS tag can give away a home)
    #[arg(long)]
    no_location: bool,
    /// Refuse a file cut short (a ZIP or XLSX without its central directory, a .gz/.zst
    /// stream without its end) with an error naming the cause. Without it the complete
    /// records before the cut are read and `meta.warnings` says what was lost
    #[arg(long)]
    reject_damaged: bool,
    /// Type a given entity list (`{"entities":[{key, name, description}]}`, a JSON array
    /// or JSON Lines of those objects) into the `--schema` classes instead of extracting
    /// facts: one entity per key and class, keyed by `key`, answers that name an unknown
    /// class or two disjoint classes sent back to the model once, then dropped and counted
    /// in `meta.entity_typing`
    #[arg(long, requires = "schema")]
    type_entities: bool,
    /// Things per model request with `--type-entities` [default: 45]
    #[arg(long, value_name = "N", requires = "type_entities", value_parser = clap::value_parser!(u32).range(1..))]
    batch_size: Option<u32>,
    /// Entities you already know (JSON or YAML list of {type, name, aliases, keys}): a
    /// match gets your name, keys and a document-independent id
    #[arg(long, value_name = "FILE")]
    known_entities: Option<PathBuf>,
    /// Namespace for entity and vocabulary IRIs in JSON-LD and Turtle output
    /// [default: urn:ontology-anything:]
    #[arg(long)]
    base_iri: Option<String>,
    /// Strict mode: read once more with relation ends hidden and hold facts stated
    /// against a relation type's direction as `schema_violation` (doubles model calls)
    #[arg(long)]
    check_direction: bool,
    /// Evidence and logic verification level (`l0`..`l4`): L0 unchecked, L1 citation match,
    /// L2 semantic support, L3 cross-source corroboration, L4 logical/schema consistency
    #[arg(long, value_enum, ignore_case = true)]
    verification_level: Option<CliVerificationLevel>,
    /// Policy when verification detects a conflict or failure (`warn`, `hold`, `reject`)
    #[arg(long, value_enum, ignore_case = true)]
    verification_policy: Option<CliVerificationPolicy>,
    /// Execution mode controlling rule/model/verification routing (`fast`, `economical`,
    /// `balanced`, `verified`)
    #[arg(long, value_enum, ignore_case = true)]
    execution_mode: Option<CliExecutionMode>,
    /// Folder input: merge every extracted file into one unified ontology graph (supporting
    /// any `-f` output format) with cross-file entity linking instead of JSON Lines
    #[arg(long)]
    merge: bool,
    /// Write to this file instead of stdout
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Pretty-print JSON [default: on when writing to a terminal]
    #[arg(long)]
    pretty: bool,
    /// Print a JSON loss report to stderr: how many source locations, evidence quotes,
    /// temporal qualifiers and subclass_of links of the facts the `-f` format kept.
    /// The output itself is unchanged
    #[arg(long)]
    loss_report: bool,
    /// property_graph only: leave out superseded and retracted facts and the relations
    /// that end at a left-out entity; the counts go to meta.warnings
    #[arg(long)]
    current_only: bool,
    /// Log progress to stderr
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
enum Format {
    PropertyGraph,
    JsonLd,
    AutoOntologyMcp,
    Turtle,
    #[value(name = "neo4j_csv")]
    Neo4jCsv,
    #[value(name = "graphml")]
    GraphMl,
    Mermaid,
}

impl Format {
    fn output(self) -> OutputFormat {
        match self {
            Format::PropertyGraph => OutputFormat::PropertyGraph,
            Format::JsonLd => OutputFormat::JsonLd,
            Format::AutoOntologyMcp => OutputFormat::AutoOntologyMcp,
            Format::Turtle => OutputFormat::Turtle,
            Format::Neo4jCsv => OutputFormat::Neo4jCsv,
            Format::GraphMl => OutputFormat::GraphMl,
            Format::Mermaid => OutputFormat::Mermaid,
        }
    }
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Mode {
    Strict,
    Hybrid,
    Auto,
    /// Free extraction: the `--schema` file is read and checked, but the strategy never
    /// sees it, so entities, relations and their quotes come out as the source states
    /// them. Run it beside `strict` on the same input to catch a schema rule (such as a
    /// relation with its ends swapped) that bent the strict facts.
    #[value(alias = "unconstrained")]
    Open,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "lowercase")]
enum CliVerificationLevel {
    L0,
    L1,
    L2,
    L3,
    L4,
}

impl CliVerificationLevel {
    fn into_level(self) -> VerificationLevel {
        match self {
            CliVerificationLevel::L0 => VerificationLevel::L0,
            CliVerificationLevel::L1 => VerificationLevel::L1,
            CliVerificationLevel::L2 => VerificationLevel::L2,
            CliVerificationLevel::L3 => VerificationLevel::L3,
            CliVerificationLevel::L4 => VerificationLevel::L4,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "lowercase")]
enum CliVerificationPolicy {
    Warn,
    Hold,
    Reject,
}

impl CliVerificationPolicy {
    fn into_policy(self) -> VerificationPolicy {
        match self {
            CliVerificationPolicy::Warn => VerificationPolicy::Warn,
            CliVerificationPolicy::Hold => VerificationPolicy::Hold,
            CliVerificationPolicy::Reject => VerificationPolicy::Reject,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum CliOnConflict {
    Update,
    Skip,
    Error,
    Flag,
}

impl CliOnConflict {
    fn into_policy(self) -> AomOnConflict {
        match self {
            CliOnConflict::Update => AomOnConflict::Update,
            CliOnConflict::Skip => AomOnConflict::Skip,
            CliOnConflict::Error => AomOnConflict::Error,
            CliOnConflict::Flag => AomOnConflict::Flag,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "lowercase")]
enum CliExecutionMode {
    Fast,
    Economical,
    Balanced,
    Verified,
}

impl CliExecutionMode {
    fn into_mode(self) -> ExecutionMode {
        match self {
            CliExecutionMode::Fast => ExecutionMode::Fast,
            CliExecutionMode::Economical => ExecutionMode::Economical,
            CliExecutionMode::Balanced => ExecutionMode::Balanced,
            CliExecutionMode::Verified => ExecutionMode::Verified,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let res = match cli.command.unwrap_or(Cmd::Serve) {
        Cmd::Serve => {
            init_logs("info", true);
            rt.block_on(serve())
        }
        Cmd::Extract(args) => {
            init_logs(if args.verbose { "info" } else { "warn" }, false);
            rt.block_on(extract(*args))
        }
        Cmd::Doctor { json } => {
            init_logs("warn", false);
            doctor(json, &rt)
        }
        Cmd::Skill(cmd) => {
            init_logs("warn", false);
            skill(cmd)
        }
        Cmd::Strategies { json } => {
            init_logs("warn", false);
            strategies(json)
        }
        Cmd::Schema {
            file,
            yaml,
            ogs,
            warnings,
        } => {
            init_logs("warn", false);
            schema_cmd(&file, yaml, ogs, warnings.as_deref())
        }
        Cmd::Verifiers { json } => {
            init_logs("warn", false);
            verifiers(json)
        }
        Cmd::Ossie {
            lake,
            unit,
            dataset,
            out,
            verbose,
        } => {
            init_logs(if verbose { "info" } else { "warn" }, false);
            ossie(&lake, unit, dataset.as_deref(), &out)
        }
    };
    match res {
        Ok(code) => code,
        Err(e) => {
            info!(error = %e, "command failed");
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

type AnyResult<T> = Result<T, Box<dyn std::error::Error>>;

fn ossie(
    lake: &Path,
    unit: Option<String>,
    dataset: Option<&str>,
    out: &Path,
) -> AnyResult<ExitCode> {
    use ontology_engine::ontologybench;
    let unit = unit.unwrap_or_else(|| {
        lake.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unit".into())
    });
    let docs = ontologybench::build_unit(lake, &unit, dataset)?;
    for p in ontologybench::write_unit(&docs, &unit, out)? {
        println!("{}", p.display());
    }
    Ok(ExitCode::SUCCESS)
}

/// Logs go to stderr so stdout stays clean JSON for pipes.
fn init_logs(default_level: &str, json: bool) {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    if json {
        builder.json().init();
    } else {
        builder.compact().without_time().with_target(false).init();
    }
}

async fn serve() -> AnyResult<ExitCode> {
    let config = EngineConfig::from_env_or_file()?;
    let http_addr: SocketAddr = config.server.http_addr.parse()?;
    let grpc_addr: SocketAddr = config.server.grpc_addr.parse()?;

    let engine = Arc::new(OntologyEngine::new(config)?);
    let _reaper = engine.spawn_ttl_reaper(60);

    let http_router = http::router(engine.clone());
    let grpc_service = GrpcOntologyService::new(engine.clone()).into_server();

    let http_listener = tokio::net::TcpListener::bind(http_addr).await?;
    info!(%http_addr, "HTTP REST server listening");
    info!(%grpc_addr, "gRPC server listening");

    let http_srv = async move {
        axum::serve(http_listener, http_router)
            .await
            .map_err(|e| format!("HTTP server error: {e}"))
    };
    let grpc_srv = async move {
        tonic::transport::Server::builder()
            .add_service(grpc_service)
            .serve(grpc_addr)
            .await
            .map_err(|e| format!("gRPC server error: {e}"))
    };

    tokio::try_join!(http_srv, grpc_srv)?;
    Ok(ExitCode::SUCCESS)
}

async fn extract(args: ExtractArgs) -> AnyResult<ExitCode> {
    let (schema, schema_warnings, origin) = match args.schema.as_deref() {
        Some(p) => {
            let (s, w, origin) = cli::load_schema_with_lineage(p)?;
            // Rules the schema could not hold are said here too, not only in `meta.warnings`.
            for w in &w {
                eprintln!("warning: {w}");
            }
            (Some(s), w, origin)
        }
        None => (None, Vec::new(), Default::default()),
    };
    let open = args.mode == Some(Mode::Open);
    if open && args.check_direction {
        return Err(
            "--check-direction needs --mode strict: open mode never shows the schema".into(),
        );
    }
    // Open mode: the schema file is still read (its warnings stay), then withheld.
    let schema = if open {
        if schema.is_some() {
            info!("open mode: the schema is not given to the strategy");
        }
        None
    } else {
        schema
    };
    if cli::is_blank_file(&args.file) {
        return Err(format!(
            "empty file: {} holds no data to extract",
            args.file.display()
        )
        .into());
    }
    let vault_root = if cli::is_url(&args.file.to_string_lossy()) {
        None
    } else {
        cli::vault_root_for(args.vault_root.as_deref(), &args.file)?
    };
    // A Markdown file in the vault is a note, links or not.
    let note_in_vault = vault_root.as_deref().and_then(|r| {
        (args.file.is_file() && cli::is_note_file(&args.file))
            .then(|| cli::path_in(r, &args.file))
            .flatten()
    });
    if let (Some(r), None) = (vault_root.as_deref(), note_in_vault.as_deref()) {
        if args.file.is_file() {
            info!(vault = %r.display(), file = %args.file.display(), "input is not a note inside the vault; no source.original");
        }
    }
    if args.offline
        && schema.is_none()
        && note_in_vault.is_none()
        && !cli::reads_without_model(&args.file)
    {
        return Err(
            "--offline needs --schema for prose: offline mode has no model to read it \
             with. Tables (CSV, TSV, spreadsheets, JSON arrays, JSONL, Parquet, Avro, \
             Arrow/Feather, and tables inside HTML, DOCX, PDF and other documents), statistics and GIS files \
             (dBase, Shapefile, SPSS, Stata), text tables (MySQL, psql, ASCII box, \
             fixed-width, reST, Org, GFM), nested JSON, YAML, \
             TOML and XML documents, RDF data (Turtle, N-Triples, N-Quads, TriG, JSON-LD, \
             RDF/XML), graph files (GraphML, GEXF, GML, Graphviz DOT, Mermaid, Neo4j CSV, node-link and Cytoscape JSON), databases, code, subtitles, logs (Apache/nginx access, syslog, logfmt), Obsidian notes (frontmatter or [[wikilinks]]), e-mail (.eml, .msg, mbox), photos, audio, video and archives work without one; for prose pass the types to extract (see examples/team.schema.yaml)"
                .into(),
        );
    }
    let schema_mode = match (args.mode, schema.is_some()) {
        (Some(Mode::Strict), _) => SchemaMode::Strict,
        (Some(Mode::Hybrid), _) => SchemaMode::Hybrid,
        (Some(Mode::Auto | Mode::Open), _) | (None, false) => SchemaMode::Auto,
        (None, true) => SchemaMode::Hybrid,
    };
    let options = ExtractionOptions {
        base_iri: args.base_iri.clone(),
        schema_mode,
        output_format: args.format.output(),
        extraction_strategy: String::new(),
        provider: args.model.clone().map(|m| ProviderOptions {
            name: None,
            model: Some(m),
        }),
        ontology_schema: schema,
        source_title: args.title.clone(),
        source_author: args.author.clone(),
        source_uri: args.source_uri.clone(),
        on_conflict: args.on_conflict.map(CliOnConflict::into_policy),
        create_missing_refs: if args.no_create_missing_refs {
            Some(false)
        } else {
            args.create_missing_refs
        },
        pin_models: args.pin_models,
        known_entities: args
            .known_entities
            .as_deref()
            .map(cli::load_known_entities)
            .transpose()?
            .unwrap_or_default(),
        verifier: String::new(),
        source_tags: args.source_tags.iter().cloned().collect(),
        schema_warnings,
        schema_derived_from: origin.derived_from,
        schema_not_exported: origin.not_exported,
        schema_contradictions: origin.contradictions,
        property_rule_added: origin.property_rule_added,
        check_direction: args.check_direction,
        execution_mode: args.execution_mode.map(CliExecutionMode::into_mode),
        verification_level: args
            .verification_level
            .map(CliVerificationLevel::into_level),
        verification_policy: args
            .verification_policy
            .map(CliVerificationPolicy::into_policy),
        loss_report: args.loss_report,
        current_only: args.current_only,
        no_location: args.no_location,
        reject_damaged: args.reject_damaged,
        read_tables_with_model: args.read_tables_with_model,
        encoding: match args.encoding.as_deref() {
            Some(l) if ontology_engine::oa_charset::label(l).is_none() => {
                return Err(ontology_engine::schema::unknown_encoding(l).into());
            }
            l => l.map(str::to_string),
        },
        entity_typing: args.type_entities.then(|| EntityTypingOptions {
            batch_size: args.batch_size.map(|n| n as usize),
        }),
        vault: match (vault_root.as_deref(), note_in_vault) {
            (Some(r), Some(path)) => Some(Arc::new(ontology_engine::config::VaultContext {
                notes: Some(cli::vault_notes(r)),
                path: Some(path),
                original: true,
            })),
            _ => None,
        },
        ..Default::default()
    };

    // A local run has no reason to keep the server's request-size guards.
    let mut config = EngineConfig::from_env_or_file()?;
    config.limits.sync_max_bytes = config
        .limits
        .sync_max_bytes
        .max(config.limits.async_max_bytes);
    config.limits.sync_max_media_secs = u64::MAX / 1000;
    let max_download = config.limits.async_max_bytes;
    pick_provider(&mut config, &args).await?;
    let engine = Arc::new(OntologyEngine::new(config)?);
    if args.offline {
        engine.register_provider(Arc::new(OfflineProvider), true);
    }
    let mut options = options;
    if let Some(strategy) = args.strategy.as_deref().map(str::trim) {
        options.extraction_strategy = if looks_like_path(strategy) {
            let plugin = PluginStrategyConfig::from_path(Path::new(strategy))?;
            engine.register_plugin(plugin)?
        } else {
            strategy.to_string()
        };
    }
    if let Some(verifier) = args.verifier.as_deref().map(str::trim) {
        options.verifier = if looks_like_path(verifier) {
            let plugin = PluginStrategyConfig::from_path(Path::new(verifier))?;
            engine.register_verifier_plugin(plugin)?
        } else {
            verifier.to_string()
        };
    }
    let options = options;

    let input = args.file.to_string_lossy().into_owned();
    if cli::is_url(&input) {
        let dl = cli::download(&input, max_download).await?;
        let content_type = args.content_type.clone().or(dl.content_type);
        let mut url_options = options.clone();
        if url_options
            .source_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            url_options.source_uri = Some(input.clone());
        }
        let sink = stream_sink(&args);
        let mut res = extract_one(
            &engine,
            bytes::Bytes::from(dl.bytes),
            dl.filename,
            content_type,
            url_options,
            &args,
            sink.as_ref(),
        )
        .await?;
        print_loss_report(&mut res, None);
        write_result(&args, &res, sink.as_ref())?;
        return Ok(exit_for(&[res.summary]));
    }
    if args.file.is_dir() {
        if args.merge {
            return extract_dir_merged(&engine, &args, options).await;
        }
        return extract_dir(&engine, &args, options, vault_root.as_deref()).await;
    }

    let stdin = args.file == Path::new("-");
    // A Shapefile's .shp is read with the .shx, .dbf, .prj and .cpg beside it.
    if let Some(layer) = (!stdin).then(|| cli::layer_files(&args.file)).flatten() {
        let name = args
            .file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let sink = stream_sink(&args);
        let mut res = extract_layer(&engine, layer, name, options, sink.as_ref()).await?;
        print_loss_report(&mut res, None);
        write_result(&args, &res, sink.as_ref())?;
        return Ok(exit_for(&[res.summary]));
    }
    let data = if stdin {
        let mut buf = Vec::new();
        std::io::stdin().read_to_end(&mut buf)?;
        buf
    } else {
        std::fs::read(&args.file)
            .map_err(|e| format!("cannot read {}: {e}", args.file.display()))?
    };
    let filename = if stdin {
        "stdin".to_string()
    } else {
        args.file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let content_type = args
        .content_type
        .clone()
        .or_else(|| cli::content_type_for(&args.file).map(str::to_string));
    let sink = stream_sink(&args);
    let mut res = extract_one(
        &engine,
        bytes::Bytes::from(data),
        filename,
        content_type,
        options,
        &args,
        sink.as_ref(),
    )
    .await?;
    print_loss_report(&mut res, None);
    write_result(&args, &res, sink.as_ref())?;
    Ok(exit_for(&[res.summary]))
}

/// JSON is indented when asked for, or when printed to a terminal.
fn pretty_output(args: &ExtractArgs) -> bool {
    args.pretty || (args.output.is_none() && std::io::stdout().is_terminal())
}

/// Every output format is streamed into its destination while it is serialized, so a
/// large table is never held twice (as facts and as a document). A JSON document
/// re-indented for `--pretty` and a run with a loss report go through the bytes instead.
fn stream_sink(args: &ExtractArgs) -> Option<SharedSink> {
    if !streams(args) {
        return None;
    }
    if let (OutputFormat::Neo4jCsv, Some(dir)) = (args.format.output(), &args.output) {
        return Some(OutputSink::shared_dir(dir.clone()));
    }
    Some(OutputSink::shared(destination(args)))
}

/// The result is written while it is serialized (see [`stream_sink`]).
fn streams(args: &ExtractArgs) -> bool {
    !args.loss_report && !(prints_json(args, args.format.output()) && pretty_output(args))
}

/// True when the output is a JSON document, which ends in a newline: a JSON format, or
/// `neo4j_csv`'s envelope printed without `-o`. A text format is written as it is.
fn prints_json(args: &ExtractArgs, format: OutputFormat) -> bool {
    !format.is_text() || (format == OutputFormat::Neo4jCsv && args.output.is_none())
}

/// The `-o` file (created at its first write), else stdout.
fn destination(args: &ExtractArgs) -> Box<dyn Write + Send> {
    match &args.output {
        Some(path) => Box::new(LazyFile {
            path: path.clone(),
            file: None,
        }),
        None => Box::new(std::io::stdout()),
    }
}

/// Writes `ir` where `-o` (or stdout) says, as a reader opens it, while consuming it:
/// the same bytes [`stream_sink`] gets for one file.
fn write_ir_out(
    args: &ExtractArgs,
    ir: ontology_engine::ir::OntologyIR,
    format: OutputFormat,
    base_iri: Option<&str>,
    aom: ontology_engine::serializer::auto_ontology_mcp::AomSerializeOptions,
) -> AnyResult<()> {
    if let (OutputFormat::Neo4jCsv, Some(dir)) = (format, &args.output) {
        ontology_engine::serializer::write_neo4j_files(ir, dir)?;
        log_neo4j_import(dir);
        return Ok(());
    }
    let mut dest = destination(args);
    let mut out = std::io::BufWriter::with_capacity(1 << 16, &mut dest);
    ontology_engine::serializer::write_ir(
        ir,
        format,
        base_iri,
        aom,
        None,
        ontology_engine::serializer::Layout::Raw,
        &mut out,
    )?;
    if prints_json(args, format) {
        out.write_all(b"\n")?;
    }
    out.flush()?;
    info!(format = format.as_str(), output = %args.output.as_deref().map_or("stdout".into(), |p| p.display().to_string()), streamed = true, "output written");
    Ok(())
}

/// A file created at its first write: a run that fails before writing its result leaves
/// an existing file as it was.
struct LazyFile {
    path: PathBuf,
    file: Option<std::fs::File>,
}

impl Write for LazyFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.file.is_none() {
            let file = std::fs::File::create(&self.path).map_err(|e| {
                std::io::Error::new(
                    e.kind(),
                    format!("cannot write {}: {e}", self.path.display()),
                )
            })?;
            self.file = Some(file);
        }
        self.file.as_mut().map_or(Ok(0), |f| f.write(buf))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.as_mut().map_or(Ok(()), |f| f.flush())
    }
}

/// Finishes a result streamed into `sink` with its closing newline, or writes one the
/// engine handed back as bytes.
fn write_result(args: &ExtractArgs, res: &Extracted, sink: Option<&SharedSink>) -> AnyResult<()> {
    match sink.filter(|_| res.streamed) {
        Some(sink) => {
            let format = args.format.output();
            if let (OutputFormat::Neo4jCsv, Some(dir)) = (format, &args.output) {
                log_neo4j_import(dir);
                return Ok(());
            }
            let mut sink = sink.lock().map_err(|_| "output sink poisoned")?;
            if prints_json(args, format) {
                sink.write_all(b"\n")?;
            }
            sink.flush()?;
            info!(format = format.as_str(), output = %args.output.as_deref().map_or("stdout".into(), |p| p.display().to_string()), streamed = true, "output written");
            Ok(())
        }
        None => write_json(args, &res.bytes),
    }
}

/// One result as the engine serialized it, and what the CLI reads of it (counts and
/// `meta` flags), so the document is written as it is and never parsed into a tree.
struct Extracted {
    bytes: bytes::Bytes,
    summary: Summary,
    /// The result went straight to the output sink; `bytes` is empty.
    streamed: bool,
}

/// Takes `meta.loss_report` out of a result (so the output stays what it is without
/// `--loss-report`) and prints it to stderr as one JSON line, with the file it is for.
fn print_loss_report(res: &mut Extracted, file: Option<&str>) {
    if !res.summary.has_loss_report {
        return;
    }
    let Some(report) = json_bytes::meta_field(&res.bytes, "loss_report")
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(raw).ok())
    else {
        return;
    };
    if let Some(rest) = json_bytes::edit_meta(&res.bytes, &[MetaEdit::Remove("loss_report")], false)
    {
        res.bytes = rest.into();
    }
    res.summary.has_loss_report = false;
    write_loss_report(report, file);
}

fn write_loss_report(report: serde_json::Value, file: Option<&str>) {
    let line = match file {
        Some(f) => serde_json::json!({ "file": f, "loss_report": report }),
        None => report,
    };
    info!(
        format = line
            .pointer("/format")
            .or_else(|| line.pointer("/loss_report/format"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or(""),
        "loss report written to stderr"
    );
    eprintln!("{line}");
}

/// Exit status when part of an input could not be extracted (`meta.partial`).
const EXIT_PARTIAL: u8 = 3;

/// Success, or [`EXIT_PARTIAL`] with a note on stderr when any result is partial: the
/// output was written, but parts of the input are missing from it (see `meta.warnings`
/// and the `chunk_failed` held facts).
fn exit_for(results: &[Summary]) -> ExitCode {
    let partial = results.iter().filter(|s| s.partial).count();
    if partial == 0 {
        return ExitCode::SUCCESS;
    }
    for s in results.iter().filter(|s| s.partial) {
        for w in &s.warnings {
            eprintln!("warning: {w}");
        }
    }
    eprintln!(
        "warning: {partial} result(s) are partial: part of the input could not be extracted (exit status {EXIT_PARTIAL})"
    );
    warn!(partial, "partial result written");
    ExitCode::from(EXIT_PARTIAL)
}

/// Reads `file` as `extract --schema` would, prints the schema it read (stdout) and its
/// warnings (stderr), or every problem and status 1, so a schema is checked before a run.
fn schema_cmd(
    file: &Path,
    yaml: bool,
    ogs: bool,
    warnings_md: Option<&Path>,
) -> AnyResult<ExitCode> {
    let (schema, warnings) = match cli::load_schema_with_warnings(file) {
        Ok(r) => r,
        Err(e) => {
            info!(file = %file.display(), error = %e, "schema check failed");
            eprintln!("error: {e}");
            return Ok(ExitCode::FAILURE);
        }
    };
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    let out = if ogs {
        let id = file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let id = id.split('.').next().unwrap_or("schema");
        let model = ontology_engine::schema::ogs::to_ogs(&schema, id, None);
        let lost = ontology_engine::schema::ogs::not_imported(&model);
        for n in &lost {
            eprintln!(
                "warning: Neo4j OGS cannot express {} ({}): {}",
                n.title,
                n.items.len(),
                n.items.join("; ")
            );
        }
        if let Some(path) = warnings_md {
            let mut all = lost.clone();
            all.extend(ontology_engine::schema::ogs::source_not_read(&warnings));
            let page = ontology_engine::schema::ogs::not_imported_markdown(&all);
            if let Err(e) = std::fs::write(path, page) {
                eprintln!("error: cannot write {}: {e}", path.display());
                return Ok(ExitCode::FAILURE);
            }
            info!(
                path = %path.display(),
                kinds = all.len(),
                items = all.iter().map(|n| n.items.len()).sum::<usize>(),
                "ogs conversion warnings written"
            );
        }
        if yaml {
            serde_yaml::to_string(&model)?
        } else {
            serde_json::to_string_pretty(&model)? + "\n"
        }
    } else if yaml {
        serde_yaml::to_string(&schema)?
    } else {
        serde_json::to_string_pretty(&schema)? + "\n"
    };
    std::io::stdout().lock().write_all(out.as_bytes())?;
    info!(
        file = %file.display(),
        entity_types = schema.entity_types.len(),
        relation_types = schema.relation_types.len(),
        warnings = warnings.len(),
        "schema checked"
    );
    Ok(ExitCode::SUCCESS)
}

fn strategies(json: bool) -> AnyResult<ExitCode> {
    let engine = OntologyEngine::new(EngineConfig::from_env_or_file()?)?;
    let rows = engine.list_strategies();
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(ExitCode::SUCCESS);
    }
    let width = rows.iter().map(|r| r.name.len()).max().unwrap_or(0);
    let mut out = std::io::stdout().lock();
    for r in &rows {
        let kind = match r.kind {
            ontology_engine::pipeline::StrategyKind::Builtin => "built-in",
            ontology_engine::pipeline::StrategyKind::Custom => "yours",
        };
        let mark = if r.default { "  (default)" } else { "" };
        let desc = r
            .description
            .as_deref()
            .map(|d| format!("  {d}"))
            .unwrap_or_default();
        writeln!(out, "{:<width$}  {kind:<8}{desc}{mark}", r.name)?;
    }
    writeln!(
        out,
        "\nAdd your own: `extract --strategy ./my_algo.py`, or `[[strategies]]` in the config (see examples/plugins/)."
    )?;
    Ok(ExitCode::SUCCESS)
}

fn verifiers(json: bool) -> AnyResult<ExitCode> {
    let engine = OntologyEngine::new(EngineConfig::from_env_or_file()?)?;
    let rows = engine.list_verifiers();
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(ExitCode::SUCCESS);
    }
    let width = rows.iter().map(|r| r.name.len()).max().unwrap_or(0);
    let mut out = std::io::stdout().lock();
    for r in &rows {
        let mark = if r.default { "  (default)" } else { "" };
        let desc = r
            .description
            .as_deref()
            .map(|d| format!("  {d}"))
            .unwrap_or_default();
        writeln!(out, "{:<width$}{desc}{mark}", r.name)?;
    }
    writeln!(
        out,
        "\nAdd your own: `extract --verifier ./my_verifier.py`, or `[[verifiers]]` in the config (see examples/plugins/)."
    )?;
    Ok(ExitCode::SUCCESS)
}

async fn extract_one(
    engine: &Arc<OntologyEngine>,
    data: bytes::Bytes,
    filename: String,
    content_type: Option<String>,
    options: ExtractionOptions,
    args: &ExtractArgs,
    sink: Option<&SharedSink>,
) -> AnyResult<Extracted> {
    info!(
        file = %filename,
        bytes = data.len(),
        content_type = content_type.as_deref().unwrap_or("auto"),
        mode = options.schema_mode.as_str(),
        offline = args.offline,
        "extract started"
    );
    // The engine's bytes are kept as they are; only counts and `meta` are read from them.
    let bytes = match sink {
        Some(sink) => {
            let res = engine
                .extract_sync_json_into(data, filename.clone(), content_type, options, sink.clone())
                .await;
            // A failed write is reported as the I/O error it is.
            if let Some(e) = sink.lock().ok().and_then(|mut s| s.take_error()) {
                return Err(e.into());
            }
            res?
        }
        None => {
            engine
                .extract_sync_json_bytes(data, filename.clone(), content_type, options)
                .await?
        }
    };
    let res = extracted(bytes, sink)?;
    info!(file = %filename, entities = res.summary.entities, relations = res.summary.relations, bytes = res.bytes.len(), streamed = res.streamed, "extract finished");
    Ok(res)
}

/// Extracts one Shapefile layer (or a dBase table with its sidecars) read as one input.
async fn extract_layer(
    engine: &Arc<OntologyEngine>,
    files: Vec<(String, bytes::Bytes)>,
    name: String,
    options: ExtractionOptions,
    sink: Option<&SharedSink>,
) -> AnyResult<Extracted> {
    info!(file = %name, files = files.len(), mode = options.schema_mode.as_str(), "layer extract started");
    #[cfg(feature = "documents")]
    let bytes = engine
        .extract_files_json(files, name.clone(), options, sink.cloned())
        .await;
    #[cfg(not(feature = "documents"))]
    let bytes = {
        let (_, main) = files.into_iter().next().unwrap_or_default();
        let ct = cli::content_type_for(Path::new(&name)).map(str::to_string);
        engine
            .extract_sync_json_bytes(main, name.clone(), ct, options)
            .await
    };
    if let Some(e) = sink.and_then(|s| s.lock().ok()?.take_error()) {
        return Err(e.into());
    }
    let res = extracted(bytes?, sink)?;
    info!(file = %name, entities = res.summary.entities, relations = res.summary.relations, "layer extract finished");
    Ok(res)
}

/// What the engine handed back, or wrote into `sink`: a failed write is reported as the
/// I/O error it is.
fn extracted(bytes: bytes::Bytes, sink: Option<&SharedSink>) -> AnyResult<Extracted> {
    if let Some(e) = sink.and_then(|s| s.lock().ok()?.take_error()) {
        return Err(e.into());
    }
    let written = sink.and_then(|s| s.lock().ok()?.take_written());
    let streamed = written.is_some();
    let summary = written.unwrap_or_else(|| json_bytes::summarize(&bytes));
    Ok(Extracted {
        bytes,
        summary,
        streamed,
    })
}

/// Writes a result: the text of a text format, the files of a multi-file format, or the
/// JSON document as the engine serialized it (re-indented only for `--pretty`).
fn write_json(args: &ExtractArgs, json: &[u8]) -> AnyResult<()> {
    let format = args.format.output();
    let envelope = format
        .is_text()
        .then(|| json_bytes::Envelope::read(json))
        .flatten();
    if let Some(envelope) = &envelope {
        if let Some((_, content)) = envelope.text() {
            match &args.output {
                Some(path) => std::fs::write(path, content)
                    .map_err(|e| format!("cannot write {}: {e}", path.display()))?,
                None => std::io::stdout().lock().write_all(content.as_bytes())?,
            }
            info!(format = format.as_str(), bytes = content.len(), output = %args.output.as_deref().map_or("stdout".into(), |p| p.display().to_string()), "output written");
            return Ok(());
        }
        if let (Some(dir), Some(files)) = (&args.output, envelope.files.as_ref()) {
            return write_files(dir, files);
        }
    }
    let pretty = pretty_output(args);
    let pretty_bytes;
    let bytes: &[u8] = if pretty {
        info!(
            bytes = json.len(),
            "pretty output: result re-indented through a JSON tree"
        );
        let v: serde_json::Value = serde_json::from_slice(json)?;
        pretty_bytes = serde_json::to_vec_pretty(&v)?;
        &pretty_bytes
    } else {
        json
    };
    let write = |w: &mut dyn Write| -> std::io::Result<()> {
        w.write_all(bytes)?;
        w.write_all(b"\n")?;
        w.flush()
    };
    match &args.output {
        Some(path) => std::fs::File::create(path)
            .and_then(|mut f| write(&mut f))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?,
        None => write(&mut std::io::stdout().lock())?,
    }
    info!(output = %args.output.as_deref().map_or("stdout".into(), |p| p.display().to_string()), "output written");
    Ok(())
}

/// Writes a multi-file format (`neo4j_csv`) into `dir` and says how to import it.
fn write_files(dir: &Path, files: &serde_json::Map<String, serde_json::Value>) -> AnyResult<()> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    for (name, text) in files {
        let path = dir.join(name);
        std::fs::write(&path, text.as_str().unwrap_or_default())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    log_neo4j_import(dir);
    Ok(())
}

/// Says how to import the `neo4j_csv` files written into `dir`.
fn log_neo4j_import(dir: &Path) {
    let nodes = dir.join(ontology_engine::serializer::neo4j_csv::NODES_FILE);
    let rels = dir.join(ontology_engine::serializer::neo4j_csv::RELATIONSHIPS_FILE);
    let command = format!(
        "neo4j-admin database import full --nodes={} --relationships={} --multiline-fields=true neo4j",
        nodes.display(),
        rels.display()
    );
    info!(dir = %dir.display(), files = 3, %command, "neo4j import files written");
    eprintln!("Import into Neo4j with:\n  {command}");
}

/// One file of a folder extract, before its source is made distinct.
struct FolderInput {
    rel: String,
    /// The title the file would get with no `--title` and no collision rule.
    default_title: String,
    /// A vault note with `source.original`: the path already tells it apart.
    keeps_title: bool,
}

/// The source written for one file of a folder extract.
struct FolderSource {
    uri: Option<String>,
    /// Set on the file when it differs from [`FolderInput::default_title`], or when
    /// `--title` was passed.
    title: Option<String>,
    distinguished: bool,
}

fn encode_uri_segment(seg: &str) -> String {
    let mut out = String::new();
    for b in seg.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `BASE/<relative path>`. A trailing slash on `BASE` is not doubled. Each segment
/// percent-encodes every byte that is not an unreserved character. A query or fragment
/// on `BASE` stays after the path.
fn folder_source_uri(base: &str, rel: &str) -> String {
    let (before_hash, fragment) = match base.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (base, None),
    };
    let (path_base, query) = match before_hash.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (before_hash, None),
    };
    let mut path = path_base.trim_end_matches('/').to_string();
    for seg in rel.split('/') {
        if seg.is_empty() {
            continue;
        }
        path.push('/');
        path.push_str(&encode_uri_segment(seg));
    }
    if let Some(query) = query {
        path.push('?');
        path.push_str(query);
    }
    if let Some(fragment) = fragment {
        path.push('#');
        path.push_str(fragment);
    }
    path
}

fn title_groups(inputs: &[FolderInput], titles: &[String], honor_keeps: bool) -> Vec<Vec<usize>> {
    let mut groups: std::collections::BTreeMap<String, Vec<usize>> =
        std::collections::BTreeMap::new();
    for (i, input) in inputs.iter().enumerate() {
        if honor_keeps && input.keeps_title {
            continue;
        }
        groups.entry(titles[i].to_lowercase()).or_default().push(i);
    }
    groups.into_values().filter(|g| g.len() > 1).collect()
}

/// Files that still share a lowercase title take a title whose lowercase form differs.
/// The shortest path keeps its title, the same choice as Obsidian's `[[Name]]`.
fn break_title_ties(inputs: &[FolderInput], titles: &mut [String], honor_keeps: bool) {
    for _ in 0..4 {
        let groups = title_groups(inputs, titles, honor_keeps);
        if groups.is_empty() {
            break;
        }
        for group in groups {
            let mut order = group;
            order.sort_by(|&a, &b| {
                let (ra, rb) = (&inputs[a].rel, &inputs[b].rel);
                (ra.matches('/').count(), ra.len(), ra.as_str()).cmp(&(
                    rb.matches('/').count(),
                    rb.len(),
                    rb.as_str(),
                ))
            });
            for (n, i) in order.into_iter().enumerate().skip(1) {
                titles[i] = format!("{} ({})", inputs[i].rel, n + 1);
            }
        }
    }
}

fn assign_folder_sources(
    inputs: &[FolderInput],
    base_uri: Option<&str>,
    title_flag: Option<&str>,
) -> Vec<FolderSource> {
    let mut titles: Vec<String> = inputs
        .iter()
        .map(|input| match title_flag {
            Some(title) => format!("{title}: {}", input.rel),
            None => input.default_title.clone(),
        })
        .collect();
    // A new `--source-uri` does not stop auto-ontology-mcp from matching `lower(title)`
    // (`_find_source` uses the URI only when that URI is already stored). Colliding
    // titles are rewritten in that case too. `--title` already names each file.
    if title_flag.is_none() {
        for group in title_groups(inputs, &titles, true) {
            for i in group {
                if inputs[i].rel.contains('/') {
                    titles[i] = inputs[i].rel.clone();
                }
            }
        }
        break_title_ties(inputs, &mut titles, true);
    } else {
        break_title_ties(inputs, &mut titles, false);
    }
    inputs
        .iter()
        .enumerate()
        .map(|(i, input)| {
            let uri = base_uri.map(|base| folder_source_uri(base, &input.rel));
            let title = (title_flag.is_some() || titles[i] != input.default_title)
                .then(|| titles[i].clone());
            let distinguished = uri.is_some() || title.is_some();
            FolderSource {
                uri,
                title,
                distinguished,
            }
        })
        .collect()
}

fn apply_folder_source(options: &mut ExtractionOptions, source: &FolderSource) {
    if let Some(uri) = &source.uri {
        options.source_uri = Some(uri.clone());
    }
    if let Some(title) = &source.title {
        options.source_title = Some(title.clone());
    }
}

#[cfg(feature = "documents")]
fn note_default_title(path: &Path, rel: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(ontology_engine::preprocess::obsidian::note_title(
        rel, &text,
    ))
}

#[cfg(not(feature = "documents"))]
fn note_default_title(_path: &Path, _rel: &str) -> Option<String> {
    None
}

/// Passages the property-graph round trip dropped, captured from the prepared IR.
fn take_captured_passages(options: &ExtractionOptions) -> Vec<ontology_engine::ir::Passage> {
    options
        .ir_out
        .as_ref()
        .and_then(|slot| slot.lock().ok())
        .and_then(|mut guard| guard.take())
        .map(|ir| ir.passages)
        .unwrap_or_default()
}

fn restore_captured_passages(
    ir: &mut ontology_engine::ir::OntologyIR,
    options: &ExtractionOptions,
) {
    let passages = take_captured_passages(options);
    if !passages.is_empty() {
        ir.passages = passages;
    }
}

/// Folder input: every supported file, one JSON object per line
/// (`{"file": ..., "ontology": ...}` or `{"file": ..., "error": ...}`), in path order.
/// Skips hidden files and unsupported types with a log line. Fails only when no file
/// could be extracted.
async fn extract_dir(
    engine: &Arc<OntologyEngine>,
    args: &ExtractArgs,
    mut options: ExtractionOptions,
    vault_root: Option<&Path>,
) -> AnyResult<ExitCode> {
    let mut files = cli::walk_inputs(&args.file)?;
    let layers = cli::take_layer_bundles(&args.file, &mut files);
    let notes = NoteFolder::of(&args.file, &files, vault_root);
    let mut planned: Vec<FolderInput> = Vec::new();
    for (rel, _) in &layers {
        planned.push(FolderInput {
            rel: rel.clone(),
            default_title: rel.clone(),
            keeps_title: false,
        });
    }
    for (path, ct) in &files {
        if ct.is_none() {
            continue;
        }
        let rel = path
            .strip_prefix(&args.file)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let in_notes = notes.as_ref().and_then(|n| n.context(path)).is_some();
        let keeps_title = notes
            .as_ref()
            .and_then(|n| n.context(path))
            .is_some_and(|c| c.original);
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| rel.clone());
        let default_title = if in_notes {
            note_default_title(path, &rel).unwrap_or(file_name)
        } else {
            file_name
        };
        planned.push(FolderInput {
            rel,
            default_title,
            keeps_title,
        });
    }
    let assigned =
        assign_folder_sources(&planned, args.source_uri.as_deref(), args.title.as_deref());
    let distinguished = assigned.iter().filter(|s| s.distinguished).count();
    if distinguished > 0 {
        info!(
            files = distinguished,
            "folder extract: distinguished the source of {distinguished} {}",
            if distinguished == 1 { "file" } else { "files" }
        );
    }
    let mut source_of: std::collections::HashMap<&str, &FolderSource> =
        std::collections::HashMap::new();
    for (input, source) in planned.iter().zip(&assigned) {
        source_of.insert(input.rel.as_str(), source);
    }
    let mut out: Box<dyn Write> = match &args.output {
        Some(path) => Box::new(std::io::BufWriter::new(
            std::fs::File::create(path)
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?,
        )),
        None => Box::new(std::io::stdout().lock()),
    };
    let (mut ok, mut failed, mut skipped, mut partial) = (0usize, 0usize, 0usize, 0usize);
    // Auto mode without a schema: the schema induced for the first file is used for the
    // rest, so every file of the folder gets the same types and relations.
    let mut reuse_schema =
        options.schema_mode == SchemaMode::Auto && options.ontology_schema.is_none();
    // Shapefile layers first, each read as one input and written as one line.
    for (rel, layer) in layers {
        let mut layer_options = options.clone();
        if let Some(source) = source_of.get(rel.as_str()) {
            apply_folder_source(&mut layer_options, source);
        }
        match extract_layer(engine, layer, rel.clone(), layer_options, None).await {
            Ok(mut res) => {
                print_loss_report(&mut res, Some(&rel));
                ok += 1;
                if res.summary.partial {
                    partial += 1;
                }
                out.write_all(b"{\"file\":")?;
                serde_json::to_writer(&mut out, &rel)?;
                out.write_all(b",\"ontology\":")?;
                out.write_all(&json_bytes::one_line(&res.bytes))?;
                out.write_all(b"}")?;
            }
            Err(e) => {
                failed += 1;
                warn!(file = %rel, error = %e, "layer failed");
                serde_json::to_writer(
                    &mut out,
                    &serde_json::json!({ "file": rel, "error": e.to_string() }),
                )?;
            }
        }
        out.write_all(b"\n")?;
    }
    for (path, ct) in files {
        let rel = path
            .strip_prefix(&args.file)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let Some(ct) = ct else {
            warn!(file = %rel, "skipped: unsupported file type");
            skipped += 1;
            continue;
        };
        let content_type = args.content_type.clone().unwrap_or_else(|| ct.to_string());
        let mut file_options = options.clone();
        if let Some(source) = source_of.get(rel.as_str()) {
            apply_folder_source(&mut file_options, source);
        }
        file_options.vault = notes.as_ref().and_then(|n| n.context(&path));
        let line = match std::fs::read(&path) {
            Err(e) => Err(format!("cannot read {rel}: {e}")),
            Ok(data) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                extract_one(
                    engine,
                    bytes::Bytes::from(data),
                    name,
                    Some(content_type),
                    file_options,
                    args,
                    None,
                )
                .await
                .map_err(|e| e.to_string())
            }
        };
        match line {
            Ok(mut res) => {
                print_loss_report(&mut res, Some(&rel));
                ok += 1;
                if res.summary.partial {
                    partial += 1;
                }
                if reuse_schema {
                    if let Some(s) = schema_of(&res) {
                        info!(file = %rel, entity_types = s.entity_types.len(), relation_types = s.relation_types.len(), "schema of the first file reused for the rest of the folder");
                        options.ontology_schema = Some(s);
                        reuse_schema = false;
                    }
                }
                // `{"file": .., "ontology": ..}` around the engine's bytes as they are.
                out.write_all(b"{\"file\":")?;
                serde_json::to_writer(&mut out, &rel)?;
                out.write_all(b",\"ontology\":")?;
                out.write_all(&json_bytes::one_line(&res.bytes))?;
                out.write_all(b"}")?;
            }
            Err(e) => {
                failed += 1;
                warn!(file = %rel, error = %e, "file failed");
                serde_json::to_writer(&mut out, &serde_json::json!({ "file": rel, "error": e }))?;
            }
        }
        out.write_all(b"\n")?;
    }
    out.flush()?;
    info!(folder = %args.file.display(), ok, failed, skipped, partial, "folder extract finished");
    if ok == 0 {
        return Err(format!(
            "could not extract any file in {} ({failed} failed, {skipped} skipped)",
            args.file.display()
        )
        .into());
    }
    if partial > 0 {
        eprintln!("warning: {partial} file(s) have partial results (exit status {EXIT_PARTIAL})");
        return Ok(ExitCode::from(EXIT_PARTIAL));
    }
    Ok(ExitCode::SUCCESS)
}

/// The notes of a folder read one file at a time (JSON Lines): each note's links resolve
/// against every note of the folder, or of the vault that holds it, the way they do when
/// the folder is read together.
struct NoteFolder {
    /// The folder links resolve in: the vault when it holds the folder, else the folder.
    base: PathBuf,
    /// Every note under `base`, POSIX paths relative to it.
    notes: Vec<String>,
    /// `base` is the user's Obsidian vault, so a note's path in it is its original.
    in_vault: bool,
}

impl NoteFolder {
    /// `None` when no Markdown file of the folder is an Obsidian note and no vault
    /// holds the folder: its Markdown files are prose as before.
    fn of(
        dir: &Path,
        files: &[(PathBuf, Option<&'static str>)],
        vault_root: Option<&Path>,
    ) -> Option<Self> {
        let dir = std::fs::canonicalize(dir).ok()?;
        let vault = vault_root.filter(|v| dir.starts_with(v));
        if vault.is_none() && !files.iter().any(|(p, _)| cli::is_obsidian_note(p)) {
            return None;
        }
        let base = vault.map_or(dir, Path::to_path_buf);
        let notes = cli::vault_notes(&base);
        info!(base = %base.display(), notes = notes.len(), in_vault = vault.is_some(), "folder of notes: links resolve across its notes");
        Some(NoteFolder {
            base,
            notes,
            in_vault: vault.is_some(),
        })
    }

    fn context(&self, path: &Path) -> Option<Arc<ontology_engine::config::VaultContext>> {
        if !cli::is_note_file(path) {
            return None;
        }
        let rel = cli::path_in(&self.base, path)?;
        Some(Arc::new(ontology_engine::config::VaultContext {
            notes: Some(self.notes.clone()),
            path: Some(rel),
            original: self.in_vault,
        }))
    }
}

/// Takes the Markdown files of a merged folder out of `files` when one of them is an
/// Obsidian note, so they are read together and their links resolve across notes.
#[cfg(feature = "documents")]
fn note_bundle(
    root: &Path,
    files: &mut Vec<(PathBuf, Option<&'static str>)>,
) -> Vec<(String, bytes::Bytes)> {
    if !files.iter().any(|(p, _)| cli::is_obsidian_note(p)) {
        return Vec::new();
    }
    let mut bundle = Vec::new();
    files.retain(|(p, _)| {
        if !cli::is_note_file(p) {
            return true;
        }
        match std::fs::read(p) {
            Ok(data) => {
                let rel = p
                    .strip_prefix(root)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .replace('\\', "/");
                bundle.push((rel, bytes::Bytes::from(data)));
                false
            }
            // Left to the per-file loop, which reports it.
            Err(_) => true,
        }
    });
    info!(notes = bundle.len(), "notes of the folder read together");
    bundle
}

/// Stamps `file` on every locator in `ir` when unset, or replaces a bare filename with
/// its relative folder path (`sub/file.py`) so cross-file provenance stays unambiguous.
fn stamp_relative_file(ir: &mut ontology_engine::ir::OntologyIR, rel: &str) {
    let set = |p: &mut ontology_engine::ir::Provenance| {
        p.doc.file = Some(rel.to_string());
    };
    for e in &mut ir.entities {
        e.provenance.iter_mut().for_each(set);
    }
    for r in &mut ir.relations {
        r.provenance.iter_mut().for_each(set);
    }
    for h in &mut ir.held {
        if let Some(p) = h.provenance.as_mut() {
            set(p);
        }
    }
    for ps in &mut ir.passages {
        if !ps.locator.starts_with(rel) {
            ps.locator = format!("{rel}, {}", ps.locator);
        }
    }
}

/// At most this many table files of a folder are read together (see [`table_bundle`]).
#[cfg(feature = "documents")]
const MAX_JOINED_TABLE_FILES: usize = 256;
/// At most this many bytes of table files are read together; past either limit each file
/// is read on its own, so memory stays bounded by the largest file, not the folder.
#[cfg(feature = "documents")]
const MAX_JOINED_TABLE_BYTES: u64 = 64 << 20;

/// The table files of a folder to read together, as relative path, path and bytes.
#[cfg(feature = "documents")]
type TableBundle = Vec<(String, PathBuf, bytes::Bytes)>;

/// Takes a Neo4j admin-import export out of `files`: its CSV files with a `:ID` header
/// (nodes) and a `:START_ID` and `:END_ID` header (relationships), with the `meta.json`
/// and `schema.ogs.json` this engine writes beside them, so they are read as one graph
/// and relationships link nodes across files. Needs a nodes file and a relationships
/// file; with a forced `--content-type` none is taken.
#[cfg(feature = "documents")]
fn neo4j_bundle(
    root: &Path,
    files: &mut Vec<(PathBuf, Option<&'static str>)>,
    forced_type: bool,
) -> TableBundle {
    use oa_convert::graph_file::Neo4jFile;
    use ontology_engine::preprocess::graph::{is_export_sidecar, neo4j_kind};
    if forced_type {
        return Vec::new();
    }
    let rel_of = |path: &Path| {
        path.strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    };
    // The header is enough to tell: only the first bytes are read before a file is taken.
    let head = |path: &Path| -> Option<Vec<u8>> {
        let mut buf = vec![0u8; 8192];
        let mut f = std::fs::File::open(path).ok()?;
        let n = f.read(&mut buf).ok()?;
        buf.truncate(n);
        Some(buf)
    };
    let mut found: Vec<&Path> = Vec::new();
    let (mut nodes, mut rels) = (false, false);
    for (p, _) in files.iter() {
        if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv")) {
            continue;
        }
        match head(p).as_deref().and_then(neo4j_kind) {
            Some(Neo4jFile::Nodes) => nodes = true,
            Some(Neo4jFile::Relationships) => rels = true,
            None => continue,
        }
        found.push(p);
    }
    if !(nodes && rels) {
        return Vec::new();
    }
    let dirs: std::collections::HashSet<&Path> = found.iter().filter_map(|p| p.parent()).collect();
    let mut taken: Vec<PathBuf> = found.iter().map(|p| p.to_path_buf()).collect();
    for (p, _) in files.iter() {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if matches!(name.as_ref(), "meta.json" | "schema.ogs.json")
            && p.parent().is_some_and(|d| dirs.contains(d))
            && std::fs::read(p).is_ok_and(|d| is_export_sidecar(&name, &d))
        {
            taken.push(p.clone());
        }
    }
    let mut bundle: TableBundle = Vec::new();
    for p in &taken {
        // A file that cannot be read is left to the per-file loop, which reports it.
        if let Ok(data) = std::fs::read(p) {
            bundle.push((rel_of(p), p.clone(), bytes::Bytes::from(data)));
        }
    }
    let kept: std::collections::HashSet<&Path> =
        bundle.iter().map(|(_, p, _)| p.as_path()).collect();
    files.retain(|(p, _)| !kept.contains(p.as_path()));
    info!(
        files = bundle.len(),
        bytes = bundle.iter().map(|(_, _, b)| b.len()).sum::<usize>(),
        "neo4j csv export of the folder read as one graph"
    );
    bundle
}

/// Takes the folder's table files (CSV, TSV, spreadsheets, JSON arrays and the like: see
/// [`cli::table_file`]) out of `files`, so they are read as one input and foreign keys
/// link tables across files the way they do inside one ZIP archive. Needs two or more of
/// them. Past [`MAX_JOINED_TABLE_FILES`] or [`MAX_JOINED_TABLE_BYTES`], or with a forced
/// `--content-type`, none is taken; the returned note then says why the files were not
/// joined. Files that turn out not to be flat tables stay in `files`.
#[cfg(feature = "documents")]
fn table_bundle(
    root: &Path,
    files: &mut Vec<(PathBuf, Option<&'static str>)>,
    forced_type: bool,
) -> (TableBundle, Option<String>) {
    let rel_of = |path: &Path| {
        path.strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    };
    let candidates: Vec<(usize, u64)> = files
        .iter()
        .enumerate()
        .filter(|(_, (p, ct))| ct.is_some() && cli::may_be_table_file(p))
        .map(|(i, (p, _))| (i, std::fs::metadata(p).map_or(0, |m| m.len())))
        .collect();
    if candidates.len() < 2 || forced_type {
        return (Vec::new(), None);
    }
    let total: u64 = candidates.iter().map(|(_, n)| n).sum();
    if candidates.len() > MAX_JOINED_TABLE_FILES || total > MAX_JOINED_TABLE_BYTES {
        warn!(
            files = candidates.len(),
            bytes = total,
            max_files = MAX_JOINED_TABLE_FILES,
            max_bytes = MAX_JOINED_TABLE_BYTES,
            "table files over the join limit; each read on its own"
        );
        let note = format!(
            "{} table files ({} MB) are over the limit of {MAX_JOINED_TABLE_FILES} files or {} MB read together, so each was read on its own and foreign keys between files were not linked",
            candidates.len(),
            total.div_ceil(1 << 20),
            MAX_JOINED_TABLE_BYTES >> 20
        );
        return (Vec::new(), Some(note));
    }
    let mut bundle: TableBundle = Vec::new();
    for &(i, _) in &candidates {
        let (path, ct) = &files[i];
        let rel = rel_of(path);
        // A file that cannot be read is left to the per-file loop, which reports it.
        let Ok(data) = std::fs::read(path) else {
            continue;
        };
        if cli::table_file(&data, *ct, Some(&rel)) {
            bundle.push((rel, path.clone(), bytes::Bytes::from(data)));
        } else {
            info!(file = %rel, "not flat tables; read on its own");
        }
    }
    if bundle.len() < 2 {
        return (Vec::new(), None);
    }
    let taken: std::collections::HashSet<&Path> =
        bundle.iter().map(|(_, p, _)| p.as_path()).collect();
    files.retain(|(p, _)| !taken.contains(p.as_path()));
    info!(
        files = bundle.len(),
        bytes = bundle.iter().map(|(_, _, b)| b.len()).sum::<usize>(),
        "table files of the folder read together to link foreign keys across files"
    );
    (bundle, None)
}

/// The bundled files as the folder walk lists them, to read them one by one instead.
#[cfg(feature = "documents")]
fn bundle_paths(bundle: &TableBundle) -> Vec<(PathBuf, Option<&'static str>)> {
    bundle
        .iter()
        .map(|(_, p, _)| (p.clone(), cli::content_type_for(p)))
        .collect()
}

/// The note for table files that could not be read together.
#[cfg(feature = "documents")]
fn not_joined(n: usize, e: &str) -> String {
    format!(
        "the {n} table files could not be read together ({e}), so each was read on its own and foreign keys between files were not linked"
    )
}

/// Folder input with `--merge`: extracts every supported file, links shared entities
/// across files (by name, alias, email, DOI, UID or schema keys), and serializes one
/// unified ontology in the requested `-f` output format. Table files are read together
/// first ([`table_bundle`]), so foreign keys link tables across files as in a ZIP.
async fn extract_dir_merged(
    engine: &Arc<OntologyEngine>,
    args: &ExtractArgs,
    mut options: ExtractionOptions,
) -> AnyResult<ExitCode> {
    #[allow(unused_mut)]
    let mut files = cli::walk_inputs(&args.file)?;
    let layers = cli::take_layer_bundles(&args.file, &mut files);
    // Notes that leave the result whole (it is not partial for them).
    #[allow(unused_mut)]
    let mut notes: Vec<String> = Vec::new();
    let dir_name = args
        .file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    #[cfg(feature = "documents")]
    let mut bundle = {
        let mut graph = neo4j_bundle(&args.file, &mut files, args.content_type.is_some());
        let (bundle, note) = table_bundle(&args.file, &mut files, args.content_type.is_some());
        notes.extend(note);
        graph.extend(bundle);
        graph
    };
    // A folder of tables only is one input, read and written like a ZIP of it: streamed
    // into the output, never parsed back from JSON nor merged, so it takes no more memory.
    #[cfg(feature = "documents")]
    if !bundle.is_empty() && files.iter().all(|(_, ct)| ct.is_none()) {
        let n = bundle.len();
        let paths = bundle_paths(&bundle);
        let mut direct = options.clone();
        if direct.source_title.is_none() && !dir_name.is_empty() {
            direct.source_title = Some(dir_name.clone());
        }
        let sink = stream_sink(args);
        let joined = std::mem::take(&mut bundle)
            .into_iter()
            .map(|(rel, _, b)| (rel, b))
            .collect();
        match engine
            .extract_files_json(joined, dir_name.clone(), direct, sink.clone())
            .await
        {
            Ok(bytes) => {
                let mut res = extracted(bytes, sink.as_ref())?;
                for (path, _) in &files {
                    warn!(file = %path.display(), "skipped: unsupported file type");
                }
                info!(folder = %args.file.display(), files = n, entities = res.summary.entities, relations = res.summary.relations, streamed = res.streamed, "folder of tables read as one input");
                print_loss_report(&mut res, None);
                write_result(args, &res, sink.as_ref())?;
                return Ok(exit_for(&[res.summary]));
            }
            Err(e) => {
                // A failed write is not retried: it is reported as the I/O error it is.
                if let Some(io) = sink.as_ref().and_then(|s| s.lock().ok()?.take_error()) {
                    return Err(io.into());
                }
                // Read one by one instead: each file still gets its facts.
                warn!(files = n, error = %e, "table files could not be read together; each read on its own");
                notes.push(not_joined(n, &e.to_string()));
                files.splice(0..0, paths);
            }
        }
    }
    // The property-graph bytes parsed below do not carry passages. Each extract stores
    // the prepared IR here so those passages can be put back.
    options.ir_out = Some(std::sync::Arc::new(std::sync::Mutex::new(None)));
    let target_format = options.output_format;
    let base_iri = options.base_iri.clone();
    let aom_options = ontology_engine::serializer::auto_ontology_mcp::AomSerializeOptions {
        on_conflict: options.on_conflict.unwrap_or_default(),
        create_missing_refs: options.create_missing_refs.unwrap_or(true),
    };
    let known_entities = options.known_entities.clone();
    let source_tags = options.source_tags.clone();
    let source_uri = options.source_uri.clone();
    let schema_warnings = options.schema_warnings.clone();
    let schema_derived_from = options.schema_derived_from.clone();
    let schema_not_exported = options.schema_not_exported.clone();
    let schema_contradictions = options.schema_contradictions.clone();
    let property_rule_added = options.property_rule_added.clone();
    let verification_level = options.verification_level.take();
    let verification_policy = options.verification_policy;
    let user_schema = options.ontology_schema.clone();
    // Each file is read as a property graph; `current_only` is for the `-f` output, so a
    // file keeps its retired facts unless that output is a property graph.
    let ignored_current_only = (options.current_only
        && target_format != OutputFormat::PropertyGraph)
        .then(|| {
            warn!(
                format = target_format.as_str(),
                "current_only ignored: it applies to property_graph only"
            );
            options.current_only = false;
            format!(
                "current_only applies to property_graph only; {} keeps superseded and retracted facts",
                target_format.as_str()
            )
        });
    options.output_format = OutputFormat::PropertyGraph;
    // The report is for the merged graph in the `-f` format, not for each file.
    options.loss_report = false;

    let (mut ok, mut failed, mut skipped) = (0usize, 0usize, 0usize);
    let mut warnings: Vec<String> = Vec::new();
    let mut irs: Vec<ontology_engine::ir::OntologyIR> = Vec::new();
    let mut source_texts: Vec<String> = Vec::new();
    let mut reuse_schema =
        options.schema_mode == SchemaMode::Auto && options.ontology_schema.is_none();

    #[cfg(feature = "documents")]
    {
        if !bundle.is_empty() {
            let n = bundle.len();
            if verification_level.is_some() {
                for (_, _, data) in &bundle {
                    if let Ok(text) = std::str::from_utf8(data) {
                        source_texts.push(text.to_string());
                    }
                }
            }
            let paths = bundle_paths(&bundle);
            let joined: Vec<(String, bytes::Bytes)> =
                bundle.into_iter().map(|(rel, _, b)| (rel, b)).collect();
            let res = engine
                .extract_files_json(joined, dir_name.clone(), options.clone(), None)
                .await
                .map_err(|e| e.to_string())
                .and_then(|bytes| {
                    let summary = json_bytes::summarize(&bytes);
                    let ir = serde_json::from_slice::<ontology_engine::ir::OntologyIR>(&bytes)
                        .map_err(|e| e.to_string())?;
                    Ok((
                        Extracted {
                            bytes,
                            summary,
                            streamed: false,
                        },
                        ir,
                    ))
                });
            match res {
                Ok((res, mut ir)) => {
                    restore_captured_passages(&mut ir, &options);
                    info!(
                        files = n,
                        entities = ir.entities.len(),
                        relations = ir.relations.len(),
                        "table files of the folder read together"
                    );
                    if reuse_schema {
                        if let Some(s) = schema_of(&res) {
                            info!(
                                entity_types = s.entity_types.len(),
                                relation_types = s.relation_types.len(),
                                "schema of the folder's tables reused for the rest of the folder"
                            );
                            options.ontology_schema = Some(s);
                            reuse_schema = false;
                        }
                    }
                    // Every fact already names its file by its path in the folder.
                    ok += n;
                    irs.push(ir);
                }
                Err(e) => {
                    // Read one by one instead: each file still gets its facts.
                    let _ = take_captured_passages(&options);
                    warn!(files = n, error = %e, "table files could not be read together; each read on its own");
                    notes.push(not_joined(n, &e));
                    files.splice(0..0, paths);
                }
            }
        }
    }

    // Shapefile layers, each read as one input; facts name their files by folder path.
    for (rel, layer) in layers {
        let n = layer.len();
        let res = extract_layer(engine, layer, rel.clone(), options.clone(), None)
            .await
            .map_err(|e| e.to_string())
            .and_then(|res| {
                serde_json::from_slice::<ontology_engine::ir::OntologyIR>(&res.bytes)
                    .map_err(|e| e.to_string())
            });
        match res {
            Ok(mut ir) => {
                restore_captured_passages(&mut ir, &options);
                info!(layer = %rel, files = n, entities = ir.entities.len(), "layer of the folder read");
                ok += 1;
                irs.push(ir);
            }
            Err(e) => {
                let dropped = take_captured_passages(&options);
                failed += 1;
                warn!(layer = %rel, error = %e, "layer failed");
                warnings.push(format!("{rel}: not extracted ({e})"));
                if !dropped.is_empty() {
                    warnings.push(format!("{rel}: {} passage(s) not carried", dropped.len()));
                }
            }
        }
    }

    // Notes are read together through the document readers (Obsidian vaults).
    #[cfg(feature = "documents")]
    {
        let note_files = note_bundle(&args.file, &mut files);
        if !note_files.is_empty() {
            let n = note_files.len();
            let res = engine
                .extract_files_json(note_files, dir_name.clone(), options.clone(), None)
                .await
                .map_err(|e| e.to_string())
                .and_then(|bytes| {
                    serde_json::from_slice::<ontology_engine::ir::OntologyIR>(&bytes)
                        .map_err(|e| e.to_string())
                });
            match res {
                Ok(mut ir) => {
                    restore_captured_passages(&mut ir, &options);
                    info!(
                        notes = n,
                        entities = ir.entities.len(),
                        relations = ir.relations.len(),
                        passages = ir.passages.len(),
                        "notes of the folder read together"
                    );
                    ok += n;
                    irs.push(ir);
                }
                Err(e) => {
                    let dropped = take_captured_passages(&options);
                    failed += n;
                    warn!(notes = n, error = %e, "notes of the folder could not be read");
                    warnings.push(format!("{n} notes not extracted ({e})"));
                    if !dropped.is_empty() {
                        warnings.push(format!(
                            "{} passage(s) from {n} notes not carried",
                            dropped.len()
                        ));
                    }
                }
            }
        }
    }
    for (path, ct) in files {
        let rel = path
            .strip_prefix(&args.file)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let Some(ct) = ct else {
            warn!(file = %rel, "skipped: unsupported file type");
            skipped += 1;
            continue;
        };
        // Offline without a schema, prose has nothing to read it: skipped with the note a
        // ZIP of the same files gives, not counted as a failure.
        if args.offline
            && options.ontology_schema.is_none()
            && options.schema_mode == SchemaMode::Auto
            && !cli::reads_without_model(&path)
        {
            warn!(file = %rel, "offline: prose skipped; no model to read it");
            skipped += 1;
            warnings.push(format!(
                "{rel}: prose not read (offline mode has no model; pass --schema to read it)"
            ));
            continue;
        }
        let content_type = args.content_type.clone().unwrap_or_else(|| ct.to_string());
        let res = match std::fs::read(&path) {
            Err(e) => Err(format!("cannot read {rel}: {e}")),
            Ok(data) => {
                if verification_level.is_some() {
                    if let Ok(text) = std::str::from_utf8(&data) {
                        source_texts.push(text.to_string());
                    }
                }
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                #[allow(unused_mut)]
                let mut file_options = options.clone();
                #[cfg(feature = "documents")]
                if user_schema.is_none()
                    && !args.read_tables_with_model
                    && engine
                        .strategies
                        .read()
                        .unwrap()
                        .is_builtin(&file_options.extraction_strategy)
                    && cli::deterministic_structured_file(&data, Some(&content_type), Some(&name))
                {
                    file_options.ontology_schema = None;
                }
                extract_one(
                    engine,
                    bytes::Bytes::from(data),
                    name,
                    Some(content_type),
                    file_options,
                    args,
                    None,
                )
                .await
                .map_err(|e| e.to_string())
            }
        };
        match res {
            Ok(res) => {
                if reuse_schema {
                    if let Some(s) = schema_of(&res) {
                        info!(file = %rel, entity_types = s.entity_types.len(), relation_types = s.relation_types.len(), "schema of the first file reused for the rest of the folder");
                        options.ontology_schema = Some(s);
                        reuse_schema = false;
                    }
                }
                match serde_json::from_slice::<ontology_engine::ir::OntologyIR>(&res.bytes) {
                    Ok(mut ir) => {
                        restore_captured_passages(&mut ir, &options);
                        ok += 1;
                        stamp_relative_file(&mut ir, &rel);
                        irs.push(ir);
                    }
                    Err(e) => {
                        let dropped = take_captured_passages(&options);
                        failed += 1;
                        warn!(file = %rel, error = %e, "file result could not be parsed as IR");
                        warnings.push(format!("{rel}: {e}"));
                        if !dropped.is_empty() {
                            warnings
                                .push(format!("{rel}: {} passage(s) not carried", dropped.len()));
                        }
                    }
                }
            }
            Err(e) => {
                let dropped = take_captured_passages(&options);
                failed += 1;
                warn!(file = %rel, error = %e, "file failed");
                warnings.push(format!("{rel}: not extracted ({e})"));
                if !dropped.is_empty() {
                    warnings.push(format!("{rel}: {} passage(s) not carried", dropped.len()));
                }
            }
        }
    }

    let merged = if user_schema.is_some() {
        ontology_engine::ir::merge_parts_with_schema(irs)
    } else {
        ontology_engine::ir::merge_parts(irs)
    };
    let Some(mut merged) = merged else {
        return Err(format!(
            "could not extract any file in {} ({failed} failed, {skipped} skipped)",
            args.file.display()
        )
        .into());
    };
    // Each file was counted alone; a relation another file states counts too.
    if let (Some(schema), None) = (&user_schema, &options.entity_typing) {
        ontology_engine::pipeline::relation_counts::settle(&mut merged, schema);
    }
    if let Some(level) = verification_level {
        let policy = verification_policy.unwrap_or(VerificationPolicy::Hold);
        let joined_source = source_texts.join("\n");
        ontology_engine::pipeline::evidence_levels::apply_verification(
            &mut merged,
            user_schema.as_ref(),
            &joined_source,
            level,
            policy,
        );
    }
    if !warnings.is_empty() {
        merged.meta.partial = true;
        merged.meta.warnings.extend(warnings);
    }
    merged.meta.warnings.extend(notes);
    // One line for every file that carried a GPS position, not one per file.
    #[cfg(feature = "documents")]
    ontology_engine::preprocess::media::collapse_location_warnings(&mut merged.meta.warnings);
    if let Some(title) = &args.title {
        merged.source.title.clone_from(title);
    } else if !dir_name.is_empty() {
        merged.source.title = dir_name;
    }
    if !known_entities.is_empty() {
        ontology_engine::ir::known::apply_known_entities(&mut merged, &known_entities);
    }
    ontology_engine::ir::resolve_held_ends(&mut merged);
    ontology_engine::schema::vocab::link_iris(&mut merged.schema);
    for w in schema_warnings.iter().chain(&ignored_current_only) {
        if !merged.meta.warnings.contains(w) {
            merged.meta.warnings.push(w.clone());
        }
    }
    if schema_derived_from.is_some() {
        merged.meta.schema_derived_from = schema_derived_from.clone();
    }
    if schema_not_exported.is_some() {
        merged.meta.schema_not_exported = schema_not_exported.clone();
    }
    if !schema_contradictions.is_empty() {
        merged.meta.schema_contradictions = schema_contradictions.clone();
    }
    if !property_rule_added.is_empty() {
        merged.meta.property_rule_added = property_rule_added.clone();
    }
    if !source_tags.is_empty() {
        merged.meta.source_tags = source_tags.clone();
        merged.source.tags = source_tags.clone();
    }
    if let Some(uri) = source_uri
        .as_deref()
        .or_else(|| source_tags.get("uri").map(String::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        merged.source.uri = Some(uri.to_string());
    }

    if streams(args) {
        let summary = Summary {
            entities: merged.entities.len(),
            relations: merged.relations.len(),
            partial: merged.meta.partial,
            warnings: merged.meta.warnings.clone(),
            route: merged.meta.route.clone(),
            has_loss_report: false,
        };
        write_ir_out(
            args,
            merged,
            target_format,
            base_iri.as_deref(),
            aom_options,
        )?;
        info!(
            folder = %args.file.display(),
            ok,
            failed,
            skipped,
            format = target_format.as_str(),
            streamed = true,
            "merged folder extract finished"
        );
        return Ok(exit_for(&[summary]));
    }
    let snapshot = args.loss_report.then(|| merged.clone());
    let bytes = ontology_engine::serializer::serialize_ir_bytes_consuming_with_options(
        merged,
        target_format,
        base_iri.as_deref(),
        aom_options,
    );
    if let Some(ir) = snapshot {
        // The report checks what the written output kept, so it reads the output back.
        let json: serde_json::Value = serde_json::from_slice(&bytes)?;
        let report = ontology_engine::serializer::loss_report::compute_loss_report(
            &ir,
            target_format,
            &json,
        );
        write_loss_report(serde_json::to_value(&report)?, None);
    }
    write_json(args, &bytes)?;
    let summary = json_bytes::summarize(&bytes);
    info!(
        folder = %args.file.display(),
        ok,
        failed,
        skipped,
        format = target_format.as_str(),
        "merged folder extract finished"
    );
    Ok(exit_for(&[summary]))
}

/// The schema an output used (property graph and JSON-LD both carry it), when valid.
fn schema_of(res: &Extracted) -> Option<ontology_engine::schema::OntologySchema> {
    // Types read from code, chats or maps without a model say nothing about prose files.
    if res.summary.route.as_deref() == Some("deterministic") {
        return None;
    }
    #[derive(serde::Deserialize)]
    struct SchemaOnly {
        schema: Option<ontology_engine::schema::OntologySchema>,
    }
    let s = serde_json::from_slice::<SchemaOnly>(&res.bytes)
        .ok()?
        .schema?;
    s.validate().is_ok().then_some(s)
}

/// Applies `--provider` and `--base-url`: a `--base-url` server is registered (as `local`
/// unless `--provider` names it) and becomes the default; `--provider` alone picks a
/// registered one. Without `--model`, the first model the server lists is used.
async fn pick_provider(config: &mut EngineConfig, args: &ExtractArgs) -> AnyResult<()> {
    let name = args
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());
    if let Some(url) = args.base_url.as_deref().map(str::trim) {
        let name = name.unwrap_or("local");
        let configured = config
            .providers
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.text_model.clone());
        let model = match args
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            Some(m) => m.to_string(),
            None if configured.is_some() => configured.unwrap_or_default(),
            None => {
                let models = ontology_engine::provider::openai_compatible::list_models(
                    url,
                    None,
                    std::time::Duration::from_secs(10),
                )
                .await?;
                let first = models.into_iter().next().ok_or_else(|| {
                    format!("{url}/models lists no model; pass --model (e.g. --model llama3.1)")
                })?;
                info!(model = %first, "no --model given; using the first model the server lists");
                first
            }
        };
        match config.providers.iter_mut().find(|p| p.name == name) {
            Some(p) => {
                p.base_url = url.to_string();
                p.text_model = model;
            }
            None => config
                .providers
                .push(ProviderEntry::openai_compatible(name, url, &model)),
        }
        config.provider.default_provider = name.to_string();
        info!(provider = %name, base_url = %url, "local model server selected");
    } else if let Some(name) = name {
        config.provider.default_provider = name.to_string();
    }
    Ok(())
}

fn doctor(json: bool, rt: &tokio::runtime::Runtime) -> AnyResult<ExitCode> {
    let mut checks = cli::doctor();
    if let Ok(config) = EngineConfig::from_env_or_file() {
        checks.extend(rt.block_on(cli::provider_checks(&config)));
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&checks)?);
    } else {
        for c in &checks {
            let mark = if c.ok {
                "✓"
            } else if c.required {
                "✗"
            } else {
                "!"
            };
            println!("{mark} {:<12} {}", c.name, c.detail);
        }
    }
    let healthy = checks.iter().all(|c| c.ok || !c.required);
    Ok(if healthy {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn skill(cmd: SkillCmd) -> AnyResult<ExitCode> {
    match cmd {
        SkillCmd::Show => print!("{}", cli::SKILL_MD),
        SkillCmd::Install {
            agent,
            project,
            dir,
        } => {
            let dirs = if let Some(dir) = dir {
                vec![dir]
            } else if project {
                let cwd = std::env::current_dir()?;
                match agent {
                    None => vec![cli::SkillAgent::Agents.project_dir(&cwd)],
                    Some(AgentTarget::All) => cli::SkillAgent::ALL
                        .iter()
                        .map(|a| a.project_dir(&cwd))
                        .collect(),
                    Some(target) => vec![target.to_skill_agent().unwrap().project_dir(&cwd)],
                }
            } else {
                let home = cli::home_dir().ok_or("cannot find a home folder; pass --dir")?;
                match agent {
                    None => cli::auto_skill_dirs(&home),
                    Some(AgentTarget::All) => cli::SkillAgent::ALL
                        .iter()
                        .map(|a| a.personal_dir(&home))
                        .collect(),
                    Some(target) => vec![target.to_skill_agent().unwrap().personal_dir(&home)],
                }
            };
            let mut done: Vec<PathBuf> = Vec::new();
            for dir in dirs {
                // Antigravity shares `.agents/skills` with the Agent Skills standard.
                if done.contains(&dir) {
                    continue;
                }
                let path = cli::install_skill(&dir)?;
                done.push(dir);
                println!("installed {}", path.display());
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `--source-tag key=value`: a non-empty key, any value.
fn parse_source_tag(raw: &str) -> Result<(String, String), String> {
    match raw.split_once('=') {
        Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_string(), v.to_string())),
        _ => Err(format!("expected KEY=VALUE, got `{raw}`")),
    }
}
