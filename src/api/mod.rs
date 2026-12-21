pub mod grpc;
pub mod http;

use bytes::Bytes;
use futures::FutureExt;
use serde_json::Value;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Semaphore;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::cache::ContentCache;
use crate::config::EngineConfig;
use crate::error::{EngineError, Result};
use crate::jobs::{JobManager, JobState, JobStatus};
use crate::metrics::EngineMetrics;
use crate::pipeline::plugin::{CommandStrategy, PluginStrategyConfig};
use crate::pipeline::verifier::{CommandVerifier, Verifier, VerifierInfo, VerifierRegistry};
use crate::pipeline::{ExtractionStrategy, PipelineContext, StrategyInfo, StrategyRegistry};
use crate::preprocess::preprocess_parts_named;
use crate::provider::openai_compatible::OpenAICompatibleProvider;
use crate::provider::openrouter::OpenRouterProvider;
use crate::provider::{ModelProvider, ProviderRegistry};
use crate::schema::ExtractionOptions;
use crate::serializer::json_bytes::{self, MetaEdit};
use crate::serializer::serialize_ir_bytes_consuming_with_options;

/// What one extraction reads: one upload, or several files read as one input.
enum Payload {
    One(Bytes),
    /// Relative path and bytes of each file.
    #[cfg(feature = "documents")]
    Files(Vec<(String, Bytes)>),
}

impl Payload {
    fn len(&self) -> usize {
        match self {
            Payload::One(b) => b.len(),
            #[cfg(feature = "documents")]
            Payload::Files(f) => f.iter().map(|(_, b)| b.len()).sum(),
        }
    }

    /// BLAKE3 of the upload; for files, of each path and its bytes, length-prefixed so
    /// no two different sets of files hash alike, nor files like a single upload.
    fn hash(&self) -> String {
        match self {
            Payload::One(b) => ContentCache::hash_bytes(b),
            #[cfg(feature = "documents")]
            Payload::Files(files) => {
                let mut h = blake3::Hasher::new();
                h.update(b"ontology-anything/files\0");
                for (path, data) in files {
                    h.update(&(path.len() as u64).to_le_bytes());
                    h.update(path.as_bytes());
                    h.update(&(data.len() as u64).to_le_bytes());
                    h.update(data);
                }
                h.finalize().to_hex().to_string()
            }
        }
    }
}

pub struct OntologyEngine {
    pub config: EngineConfig,
    pub providers: std::sync::RwLock<ProviderRegistry>,
    pub strategies: std::sync::RwLock<StrategyRegistry>,
    pub verifiers: std::sync::RwLock<VerifierRegistry>,
    pub cache: Arc<ContentCache>,
    pub request_semaphore: Arc<Semaphore>,
    pub ai_semaphore: Arc<Semaphore>,
    pub metrics: Arc<EngineMetrics>,
    pub jobs: Arc<JobManager>,
}

impl OntologyEngine {
    pub fn new(config: EngineConfig) -> Result<Self> {
        let mut providers = ProviderRegistry::new(config.provider.default_provider.clone());
        let openrouter = OpenRouterProvider::new(config.provider.openrouter.clone())?;
        providers.register(Arc::new(openrouter));
        // `offline` is a provider like any other: picked by name in a request, a job or
        // `default_provider`, it reads tables, nested documents and metadata without a model.
        providers.register(Arc::new(crate::provider::offline::OfflineProvider));
        for entry in &config.providers {
            if providers.contains(entry.name.trim()) {
                return Err(EngineError::Config(format!(
                    "[[providers]] '{}' is defined twice (or reuses a built-in provider name)",
                    entry.name.trim()
                )));
            }
            providers.register(Arc::new(OpenAICompatibleProvider::new(entry.clone())?));
        }
        let default_provider = providers.default_name().to_string();
        if !providers.contains(&default_provider) {
            return Err(EngineError::Config(format!(
                "default_provider '{default_provider}' is not a registered provider; add it as [[providers]] or pick openrouter or offline"
            )));
        }
        info!(default = %default_provider, extra = config.providers.len(), names = %providers.names().join(","), "model providers registered");

        let cache = Arc::new(ContentCache::new(config.cache.max_entries));
        let request_semaphore =
            Arc::new(Semaphore::new(config.limits.max_concurrent_requests.max(1)));
        let ai_semaphore = Arc::new(Semaphore::new(config.limits.max_concurrent_ai_calls.max(1)));
        let metrics = Arc::new(EngineMetrics::default());
        let jobs = Arc::new(JobManager::new(
            config.limits.max_concurrent_jobs,
            config.limits.max_queued_jobs,
            config.limits.job_ttl_secs,
            None,
        )?);

        let mut strategies = StrategyRegistry::default();
        for plugin in &config.strategies {
            strategies.register(Arc::new(CommandStrategy::new(plugin.clone())?));
            info!(strategy = %plugin.name, command = %plugin.command.join(" "), "plugin strategy registered");
        }
        if let Some(name) = &config.pipeline.default_strategy {
            strategies.set_default(name)?;
        }
        let mut verifiers = VerifierRegistry::default();
        for plugin in &config.verifiers {
            verifiers.register(Arc::new(CommandVerifier::new(plugin.clone())?));
            info!(verifier = %plugin.name, command = %plugin.command.join(" "), "plugin verifier registered");
        }

        Ok(Self {
            config,
            providers: std::sync::RwLock::new(providers),
            strategies: std::sync::RwLock::new(strategies),
            verifiers: std::sync::RwLock::new(verifiers),
            cache,
            request_semaphore,
            ai_semaphore,
            metrics,
            jobs,
        })
    }

    pub fn register_provider(&self, provider: Arc<dyn ModelProvider>, make_default: bool) {
        let mut reg = self.providers.write().unwrap();
        let name = provider.name().to_string();
        reg.register(provider);
        if make_default {
            reg.set_default(name);
        }
    }

    pub fn register_strategy(&self, strategy: Arc<dyn ExtractionStrategy>) {
        let mut reg = self.strategies.write().unwrap();
        reg.register(strategy);
    }

    /// Registers an external program as a strategy and returns its name.
    pub fn register_plugin(&self, plugin: PluginStrategyConfig) -> Result<String> {
        let name = plugin.name.clone();
        info!(strategy = %name, command = %plugin.command.join(" "), "plugin strategy registered");
        self.register_strategy(Arc::new(CommandStrategy::new(plugin)?));
        Ok(name)
    }

    /// Makes a registered strategy the one used when a request names none.
    pub fn set_default_strategy(&self, name: &str) -> Result<()> {
        self.strategies.write().unwrap().set_default(name)
    }

    pub fn register_verifier(&self, verifier: Arc<dyn Verifier>) {
        self.verifiers.write().unwrap().register(verifier);
    }

    /// Registers an external program as an evidence verifier and returns its name.
    pub fn register_verifier_plugin(&self, plugin: PluginStrategyConfig) -> Result<String> {
        let name = plugin.name.clone();
        info!(verifier = %name, command = %plugin.command.join(" "), "plugin verifier registered");
        self.register_verifier(Arc::new(CommandVerifier::new(plugin)?));
        Ok(name)
    }

    /// Every registered evidence verifier.
    pub fn list_verifiers(&self) -> Vec<VerifierInfo> {
        self.verifiers.read().unwrap().list()
    }

    /// Every registered strategy, custom ones first.
    pub fn list_strategies(&self) -> Vec<StrategyInfo> {
        self.strategies.read().unwrap().list()
    }

    /// Synchronous extraction with concurrency backpressure, size/duration limits,
    /// BLAKE3 caching, preprocessing, strategy execution, and format serialization.
    pub async fn extract_sync(
        self: &Arc<Self>,
        data: &[u8],
        filename: String,
        content_type: Option<String>,
        options: ExtractionOptions,
    ) -> Result<Value> {
        let bytes = self
            .extract_sync_json(data, filename, content_type, options)
            .await?;
        serde_json::from_slice(&bytes)
            .map_err(|e| EngineError::Internal(format!("result is not valid JSON: {e}")))
    }

    /// Like [`Self::extract_sync`], but returns the serialized JSON document as shared
    /// bytes: no `Value` tree is built, and the result cache shares the same buffer.
    pub async fn extract_sync_json(
        self: &Arc<Self>,
        data: &[u8],
        filename: String,
        content_type: Option<String>,
        options: ExtractionOptions,
    ) -> Result<Bytes> {
        self.extract_sync_json_bytes(
            Bytes::copy_from_slice(data),
            filename,
            content_type,
            options,
        )
        .await
    }

    /// Zero-copy variant of [`Self::extract_sync_json`] for callers that already own
    /// the uploaded payload buffer.
    pub async fn extract_sync_json_bytes(
        self: &Arc<Self>,
        data: Bytes,
        filename: String,
        content_type: Option<String>,
        options: ExtractionOptions,
    ) -> Result<Bytes> {
        self.extract_sync_maybe_into(Payload::One(data), filename, content_type, options, None)
            .await
    }

    /// Like [`Self::extract_sync_json_bytes`], but the result this run serializes, in any
    /// output format, is written into `sink` fact by fact as a reader opens it (a text
    /// format's own text, not its envelope), so the whole document is never held in
    /// memory beside the facts: for a one-off run that writes the result to a file.
    ///
    /// When the result went to `sink`, [`OutputSink::written`] holds what callers read
    /// of it, the returned bytes are empty and nothing is cached. Otherwise (a cache hit,
    /// a loss report, a strategy's own JSON) nothing is written to `sink` and the bytes
    /// are returned as [`Self::extract_sync_json_bytes`] does.
    pub async fn extract_sync_json_into(
        self: &Arc<Self>,
        data: Bytes,
        filename: String,
        content_type: Option<String>,
        options: ExtractionOptions,
        sink: SharedSink,
    ) -> Result<Bytes> {
        self.extract_sync_maybe_into(
            Payload::One(data),
            filename,
            content_type,
            options,
            Some(sink),
        )
        .await
    }

    /// Reads several files as one input, the way the entries of a ZIP archive are read:
    /// tables from different files are joined by their foreign keys, and every fact's
    /// `file` is the relative path it was given with (`sales/orders.csv`). `name` names
    /// the input (a folder's name). With `sink`, the result is written there as
    /// [`Self::extract_sync_json_into`] does.
    #[cfg(feature = "documents")]
    pub async fn extract_files_json(
        self: &Arc<Self>,
        files: Vec<(String, Bytes)>,
        name: String,
        options: ExtractionOptions,
        sink: Option<SharedSink>,
    ) -> Result<Bytes> {
        self.extract_sync_maybe_into(Payload::Files(files), name, None, options, sink)
            .await
    }

    async fn extract_sync_maybe_into(
        self: &Arc<Self>,
        data: Payload,
        filename: String,
        content_type: Option<String>,
        options: ExtractionOptions,
        sink: Option<SharedSink>,
    ) -> Result<Bytes> {
        let started = Instant::now();

        // Concurrency backpressure (fail fast with 429 when saturated)
        let _req_permit = self.request_semaphore.try_acquire().map_err(|_| {
            self.metrics.record_request(0, false);
            EngineError::TooManyRequests(
                "concurrent extraction capacity exceeded; retry later".to_string(),
            )
        })?;

        if data.len() > self.config.limits.sync_max_bytes {
            self.metrics.record_request(0, false);
            return Err(EngineError::PayloadTooLarge(format!(
                "payload {} bytes exceeds sync limit of {} bytes; use async /v1/ontology/jobs",
                data.len(),
                self.config.limits.sync_max_bytes
            )));
        }

        let res = self
            .extract_internal(data, filename, content_type, options, true, sink)
            .await;

        let elapsed = started.elapsed().as_millis() as u64;
        self.metrics.record_request(elapsed, res.is_ok());
        res
    }

    /// The one entry every caller (HTTP, gRPC, CLI, jobs) extracts through. A panic
    /// anywhere below it (a parser, a strategy, a verifier, the serializer) is caught
    /// here and answered as [`EngineError::EnginePanic`] (HTTP 422), so one bad input
    /// never takes a request, a job or a folder run down with it.
    async fn extract_internal(
        self: &Arc<Self>,
        data: Payload,
        filename: String,
        content_type: Option<String>,
        options: ExtractionOptions,
        enforce_sync_duration: bool,
        sink: Option<SharedSink>,
    ) -> Result<Bytes> {
        let len = data.len();
        let kind = input_kind(&filename, content_type.as_deref());
        let content_hash = data.hash();
        let run = self.extract_unguarded(
            data,
            filename,
            content_type,
            options,
            enforce_sync_duration,
            sink,
            content_hash.clone(),
        );
        match AssertUnwindSafe(run).catch_unwind().await {
            Ok(res) => res,
            Err(_payload) => Err(self.caught_panic(&kind, len, &content_hash)),
        }
    }

    /// Logs and counts a caught panic, and builds the error the client gets. Neither
    /// names the file nor quotes its content: only its kind, size and BLAKE3 hash.
    fn caught_panic(&self, kind: &str, len: usize, content_hash: &str) -> EngineError {
        self.metrics
            .panics_caught
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        error!(
            kind,
            bytes = len,
            blake3 = content_hash,
            "extraction panicked; answered as an engine bug (422)"
        );
        let short = content_hash.get(..16).unwrap_or(content_hash);
        EngineError::EnginePanic(format!(
            "the engine crashed while reading this {kind} input ({len} bytes, blake3 {short}); \
             this is an engine bug, not your request: please report it with the hash"
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn extract_unguarded(
        self: &Arc<Self>,
        data: Payload,
        filename: String,
        content_type: Option<String>,
        options: ExtractionOptions,
        enforce_sync_duration: bool,
        sink: Option<SharedSink>,
        content_hash: String,
    ) -> Result<Bytes> {
        // `meta.elapsed_ms` counts from here to serialization: preprocessing, schema
        // induction, the strategy and post-processing, not only the strategy.
        let mut stages = Stages::new(sink);
        options.validate()?;
        let content_type = structured_type_from_name(content_type, &filename);

        // Resolve provider & strategy
        let provider_name = options.provider.as_ref().and_then(|p| p.name.as_deref());
        let provider = self.providers.read().unwrap().get(provider_name)?;
        // Entity typing reads the entity list itself; it is not a registered strategy.
        let typing = options.entity_typing.is_some();
        let strategy: Arc<dyn ExtractionStrategy> = if typing {
            Arc::new(crate::pipeline::entity_typing::EntityTypingStrategy)
        } else {
            self.strategies
                .read()
                .unwrap()
                .get(&options.extraction_strategy)?
        };
        let verifier = self.verifiers.read().unwrap().get(&options.verifier)?;

        // Fast magic-byte modality detection before heavy CPU/ffmpeg preprocessing
        // so BLAKE3 cache hits skip image resizing and video decoding entirely.
        let (detected_modality, detected_mime) = match &data {
            Payload::One(data) => {
                crate::preprocess::detect_modality(data, content_type.as_deref())?
            }
            // Files read together name their files in every fact, as an archive does.
            #[cfg(feature = "documents")]
            Payload::Files(_) => (
                crate::ir::Modality::Text,
                crate::preprocess::structured::ZIP_MIME.to_string(),
            ),
        };

        // BLAKE3 cache key (the content hash comes from `extract_internal`). Every option
        // that can change the output is keyed through `cache_digest`, so a new option is
        // keyed without being listed here; only values from outside the options are.
        let schema_hash = options
            .ontology_schema
            .as_ref()
            .map(|s| s.canonical_hash())
            .unwrap_or_else(|| "auto".to_string());
        let mut model_key = options
            .provider
            .as_ref()
            .and_then(|p| p.model.clone())
            .unwrap_or_else(|| provider.default_model_for(detected_modality));
        // A note in a vault resolves its links there and may name its original.
        let vault = vault_of(&options, &filename);
        if let Some(v) = &vault {
            model_key.push_str("+vault=");
            model_key.push_str(&v.digest());
        }
        // Bytes read in another encoding are another input.
        let forced_encoding = options.forced_encoding()?;
        // Two servers behind one provider name never share results.
        let provider_key = match provider.endpoint() {
            Some(url) => format!("{}@{url}", provider.name()),
            None => provider.name().to_string(),
        };
        // The upload's name reaches the output (`source.title`, a table's name, each
        // fact's `file`), and its declared and detected types decide how it is read.
        let request_key = request_cache_key(
            &options,
            &filename,
            content_type.as_deref(),
            &detected_mime,
            verifier.name(),
        );
        // A new typing prompt is a new result.
        let strategy_key = if typing {
            format!(
                "{}+{}",
                strategy.name(),
                crate::pipeline::entity_typing::PROMPT_VERSION
            )
        } else {
            strategy.name().to_string()
        };
        // `ir_out` wants the prepared IR. A cache hit is only the output bytes, and a
        // property graph has no passages, so that run skips the cache.
        let capturing = options.ir_out.is_some();
        let cache_key = if capturing {
            String::new()
        } else {
            ContentCache::compute_key(
                &content_hash,
                &schema_hash,
                options.schema_mode,
                &strategy_key,
                &provider_key,
                &model_key,
                options.output_format,
                &request_key,
            )
        };

        // A loss report is kept beside the result under its own key, so asking for one
        // changes neither the cached bytes nor their key; without it the run is redone.
        let cached_report = if !capturing && options.loss_report {
            self.cache.get(&loss_report_key(&cache_key))
        } else {
            None
        };
        if let Some(cached) = self
            .cache
            .get(&cache_key)
            .filter(|_| !capturing && (!options.loss_report || cached_report.is_some()))
        {
            self.metrics.record_cache_hit();
            if cached_report.is_some() {
                info!(
                    format = options.output_format.as_str(),
                    "loss report served from the cache"
                );
            }
            return mark_cache_hit(&cached, cached_report.as_deref());
        }
        self.metrics.record_cache_miss();

        // The entity list goes to the typing path as it is written, unread.
        if typing {
            let part = match data {
                Payload::One(data) => crate::pipeline::entity_typing::raw_part(&data)?,
                #[cfg(feature = "documents")]
                Payload::Files(_) => {
                    return Err(EngineError::BadRequest(
                        "entity_typing reads one entity list file, not several".into(),
                    ))
                }
            };
            info!(file = %filename, "entity typing: entity list sent to the model");
            return self
                .run_parts(
                    vec![part],
                    options,
                    provider,
                    strategy,
                    verifier,
                    filename,
                    content_hash,
                    cache_key,
                    stages,
                )
                .await;
        }

        // Preprocess on blocking pool (CPU bound: image resize, ffmpeg, WAV split, UTF-8
        // check, document conversion). Move `data` in without copying and drop it right
        // after preprocessing so the raw upload buffer is freed before model calls.
        let mut cfg_pre = self.config.preprocessing.clone();
        // Offline no model reads pixels or sound: media is read for its metadata only.
        cfg_pre.media_metadata_only = provider.name() == crate::provider::offline::OFFLINE_PROVIDER;
        cfg_pre.no_location = options.no_location;
        cfg_pre.reject_damaged = options.reject_damaged;
        cfg_pre.vault = vault;
        cfg_pre.encoding = forced_encoding;
        cfg_pre.aom_note_names =
            options.output_format == crate::schema::OutputFormat::AutoOntologyMcp;
        let ct_owned = content_type.clone();
        let name_owned = filename.clone();
        let parts = tokio::task::spawn_blocking(move || match data {
            Payload::One(data) => {
                let res = crate::preprocess::with_upload(&data, || {
                    preprocess_parts_named(
                        &data,
                        ct_owned.as_deref(),
                        Some(name_owned.as_str()).filter(|n| !n.is_empty()),
                        &cfg_pre,
                    )
                });
                drop(data);
                res
            }
            // Each file's bytes are dropped once it is read.
            #[cfg(feature = "documents")]
            Payload::Files(files) => {
                crate::preprocess::structured::preprocess_files(files, &cfg_pre)
            }
        })
        .await
        .unwrap_or_else(|e| match e.try_into_panic() {
            // Re-raised here so `extract_internal` answers it like any other panic.
            Ok(payload) => std::panic::resume_unwind(payload),
            Err(e) => Err(EngineError::Internal(format!(
                "preprocess task did not finish: {e}"
            ))),
        })?;

        if enforce_sync_duration {
            let total_ms: u64 = parts.iter().filter_map(|p| p.input.duration_ms).sum();
            let max_ms = self.config.limits.sync_max_media_secs * 1000;
            if total_ms > max_ms {
                return Err(EngineError::PayloadTooLarge(format!(
                    "media duration {}ms exceeds sync limit {}ms; use async /v1/ontology/jobs",
                    total_ms, max_ms
                )));
            }
        }

        // A file declared as JSON or JSON Lines that is empty or reads nowhere is a format
        // error, not prose for a model nor a CSV guess.
        if let [part] = parts.as_slice() {
            if let Some(e) = crate::schema::tree_induce::part_json_error(part) {
                warn!(file = %filename, error = %e, "declared JSON input unreadable");
                return Err(EngineError::UnprocessableEntity(e));
            }
        }
        // Tables and nested documents are read without a model, whatever the provider
        // (deterministic first), unless the request asks for the model
        // (`read_tables_with_model`) or names a plugin strategy, which reads its own input.
        // Offline, a document's tables are also carved out of its prose first, as the CLI's
        // check does; online, prose beside a table still goes to the model.
        let offline = provider.name() == crate::provider::offline::OFFLINE_PROVIDER;
        let is_builtin = self.strategies.read().unwrap().is_builtin(strategy.name());
        let mut parts = parts;
        let carve = options.ontology_schema.is_none()
            && options.schema_mode == crate::schema::SchemaMode::Auto
            && offline;
        note_text_tables(&mut parts, carve);
        if carve {
            crate::schema::doc_tables::carve_tables(&mut parts, &filename);
            skip_offline_prose(&mut parts, &filename);
        }
        // With a schema, nested documents (JSON, YAML, TOML, XML) are read as a tree
        // without a model and fitted to the schema (`strict` holds what does not fit,
        // `hybrid` proposes it), while flat table parts stay on `record_table` so header
        // aliases, junction tables, unit conversion and property holds keep working.
        if options.ontology_schema.is_some()
            && (offline || !options.read_tables_with_model)
            && is_builtin
            && parts.iter().any(crate::schema::tree_induce::is_nested_part)
        {
            stages.induce(|| {
                for p in &mut parts {
                    if crate::schema::tree_induce::is_nested_part(p) {
                        crate::schema::tree_induce::induce_part(p, &filename);
                    }
                }
            });
            if parts.iter().all(|p| p.prebuilt.is_some()) {
                let provider: Arc<dyn ModelProvider> = if offline {
                    info!(
                        file = %filename,
                        "offline: nested document read without a model and fitted to the schema"
                    );
                    provider
                } else {
                    info!(
                        file = %filename,
                        provider = provider.name(),
                        "deterministic-first: nested document read without a model and fitted to the schema"
                    );
                    Arc::new(crate::provider::offline::OfflineProvider)
                };
                return self
                    .run_parts(
                        parts,
                        options,
                        provider,
                        strategy,
                        verifier,
                        filename,
                        content_hash,
                        cache_key,
                        stages,
                    )
                    .await;
            }
            info!(
                file = %filename,
                provider = provider.name(),
                "nested document part(s) read without a model; remaining parts continue through the pipeline"
            );
        }
        let tables = options.ontology_schema.is_none()
            && options.schema_mode == crate::schema::SchemaMode::Auto
            && crate::schema::table_induce::table_only(&parts);
        let deterministic_first =
            tables && !offline && !options.read_tables_with_model && is_builtin;
        if tables && (offline || deterministic_first) {
            let provider: Arc<dyn ModelProvider> = if deterministic_first {
                info!(
                    file = %filename,
                    provider = provider.name(),
                    "deterministic-first: table input read without a model"
                );
                // No step can reach a model: the result is what `offline` gives.
                Arc::new(crate::provider::offline::OfflineProvider)
            } else {
                info!(file = %filename, "offline: table or nested-document schema induced without a model");
                provider
            };
            stages
                .induce(|| crate::schema::table_induce::induce_parts(&mut parts, &filename, None));
            return self
                .run_parts(
                    parts,
                    options,
                    provider,
                    strategy,
                    verifier,
                    filename,
                    content_hash,
                    cache_key,
                    stages,
                )
                .await;
        }
        if tables {
            info!(file = %filename, provider = provider.name(), "read_tables_with_model: table input sent to the model");
        }
        // Online `auto` mode without a schema on a multi-part input (archive, merged folder
        // or e-mail with attachments) that mixes prose with tables or nested documents:
        // induce the structured parts first (linking foreign keys across table files) and
        // send only the remaining prose and media parts to the model.
        if !tables
            && !offline
            && options.ontology_schema.is_none()
            && options.schema_mode == crate::schema::SchemaMode::Auto
            && parts.len() > 1
            && !options.read_tables_with_model
            && is_builtin
            && parts.iter().any(|p| {
                crate::schema::table_induce::is_table_part(p)
                    || crate::schema::tree_induce::is_tree_part(p)
            })
        {
            info!(
                file = %filename,
                provider = provider.name(),
                "deterministic-first: structured parts of multi-part input read without a model"
            );
            stages
                .induce(|| crate::schema::table_induce::induce_parts(&mut parts, &filename, None));
        }
        let backup = tables.then(|| parts.clone());
        let res = self
            .run_parts(
                parts,
                options.clone(),
                provider.clone(),
                strategy.clone(),
                verifier.clone(),
                filename.clone(),
                content_hash.clone(),
                cache_key,
                stages.clone(),
            )
            .await;
        match (res, backup) {
            (Err(EngineError::Provider(e)), Some(mut parts)) => {
                warn!(file = %filename, error = %e, "model unavailable; table schema induced without a model");
                let note = format!(
                    "the model could not be reached ({e}), so the table schema was induced without a model"
                );
                stages.induce(|| {
                    crate::schema::table_induce::induce_parts(&mut parts, &filename, Some(note))
                });
                // Not cached: the next run with a reachable model should use it.
                self.run_parts(
                    parts,
                    options,
                    provider,
                    strategy,
                    verifier,
                    filename,
                    content_hash,
                    String::new(),
                    stages,
                )
                .await
            }
            (res, _) => res,
        }
    }

    /// Runs the strategy over preprocessed parts and serializes the result. An empty
    /// `cache_key` keeps the result out of the cache.
    #[allow(clippy::too_many_arguments)]
    async fn run_parts(
        self: &Arc<Self>,
        mut parts: Vec<crate::preprocess::LocatedInput>,
        options: ExtractionOptions,
        provider: Arc<dyn ModelProvider>,
        strategy: Arc<dyn ExtractionStrategy>,
        verifier: Arc<dyn Verifier>,
        filename: String,
        content_hash: String,
        cache_key: String,
        mut stages: Stages,
    ) -> Result<Bytes> {
        let strategy_started = Instant::now();
        // A sheet's name, or the title above a table in a document, says what its rows are.
        for p in &mut parts {
            let sheet = p.locator.as_ref().and_then(|l| l.spans.first());
            let sheet = sheet.and_then(|(_, _, loc)| loc.sheet.clone());
            let title = p.carved.as_ref().and_then(|c| c.name.clone());
            p.input.table_name = sheet.or(title);
        }
        // The encoding the input was read with: the first part read from a non-UTF-8
        // file names it, and each close call adds its own warning naming the file.
        let encoding = parts.iter().find_map(|p| p.encoding);
        let mut encoding_warnings: Vec<String> = Vec::new();
        for p in &parts {
            let file = p
                .file
                .as_deref()
                .or_else(|| Some(filename.as_str()).filter(|f| !f.is_empty()));
            if let Some(w) = p.encoding.and_then(|d| d.warning(file)) {
                if !encoding_warnings.contains(&w) {
                    encoding_warnings.push(w);
                }
            }
        }
        let watch = Arc::new(crate::provider::TruncationWatch::new(provider));
        let ctx = PipelineContext {
            provider: watch.clone(),
            ai_semaphore: self.ai_semaphore.clone(),
            metrics: self.metrics.clone(),
            filename,
        };

        let mut options = options;
        let user_schema = options.ontology_schema.clone();
        if options.source_title.is_none() {
            options.source_title = parts.iter().find_map(|p| p.title.clone());
        }
        // The verifier and layered verification read the input's text; when neither
        // needs it (`exact` without `verification_level`), nothing is copied.
        let source_text: Vec<String> =
            if verifier.keeps_strategy_verdicts() && options.verification_level.is_none() {
                Vec::new()
            } else {
                parts
                    .iter()
                    .flat_map(|p| p.input.chunks.iter())
                    .filter_map(|c| c.text.clone())
                    .collect()
            };
        let post = Post {
            encoding,
            encoding_warnings: &encoding_warnings,
            verifier: verifier.as_ref(),
            source_text: &source_text,
            source_blake3: &content_hash,
            strategy: strategy.name(),
            schema: user_schema.as_ref(),
            verification_level: options.verification_level,
            verification_policy: options.verification_policy,
        };
        let n_parts = parts.len();
        // A single part written as a property graph, with nothing that rewrites facts after
        // the strategy, gets each fact's lineage while it is serialized instead of a copy
        // of it on every fact held in memory until then. The output is the same.
        let lazy_lineage = n_parts == 1
            && options.output_format == crate::schema::OutputFormat::PropertyGraph
            && options.known_entities.is_empty()
            && verifier.keeps_strategy_verdicts()
            && options.verification_level.is_none();
        if n_parts == 1 && parts[0].is_plain() {
            let part = parts.into_iter().next().unwrap();
            // Read before the strategy runs: it parses the whole input again, and done
            // after it, that parse sat on top of the finished facts at the peak.
            let repairs = table_warning(&part, false);
            let diagram = crate::pipeline::diagram::context_for(&ctx, &part.input);
            let ctx = diagram.as_ref().unwrap_or(&ctx);
            let ir = match strategy
                .extract_ir_direct(&part.input, &options, ctx)
                .await?
            {
                Some(ir) => Some(ir),
                None => match strategy
                    .extract_json_direct(&part.input, &options, ctx)
                    .await?
                {
                    Some(direct_json) => {
                        match serde_json::from_slice::<crate::ir::OntologyIR>(&direct_json) {
                            Ok(ir) => {
                                info!(
                                    strategy = strategy.name(),
                                    format = options.output_format.as_str(),
                                    "direct JSON read back into the IR"
                                );
                                Some(ir)
                            }
                            Err(e) if options.output_format.is_text() => {
                                return Err(EngineError::Internal(format!(
                                    "strategy {} returned JSON that is not a property graph, so it cannot be written as {}: {e}",
                                    strategy.name(),
                                    options.output_format.as_str()
                                )));
                            }
                            Err(e) => {
                                if options.loss_report {
                                    warn!(strategy = strategy.name(), "loss report skipped: the strategy's JSON is not a property graph");
                                }
                                warn!(strategy = strategy.name(), error = %e, "direct JSON is not a property graph; known entities not applied");
                                return Ok(self.store(
                                    cache_key,
                                    Bytes::from(mark_cut_off_json(direct_json, watch.cut_off())),
                                ));
                            }
                        }
                    }
                    None => None,
                },
            };
            let mut ir = match ir {
                Some(ir) => ir,
                None => strategy.extract(&part.input, &options, ctx).await?,
            };
            crate::pipeline::direction::check(
                strategy.as_ref(),
                &part.input,
                &options,
                ctx,
                &mut ir,
            )
            .await?;
            crate::pipeline::nary::apply(&part.input, &mut ir, user_schema.is_some());
            if user_schema.is_some() {
                let unread = crate::pipeline::schema_driven::record_table::unread_tables(
                    &ctx.filename,
                    &part.input,
                    &ir,
                );
                ir.meta.warnings.extend(unread);
            }
            ir.meta.warnings.extend(repairs);
            drop(part);
            let stamp = if lazy_lineage {
                Some(crate::pipeline::lineage::LineageStamp::for_ir(
                    &ir,
                    &content_hash,
                    strategy.name(),
                    watch.take_models(),
                    false,
                ))
            } else {
                crate::pipeline::lineage::stamp(
                    &mut ir,
                    &content_hash,
                    strategy.name(),
                    watch.take_models(),
                    false,
                );
                None
            };
            mark_cut_off(&mut ir, watch.cut_off());
            stages.strategy_ms = ms_since(strategy_started);
            let post_started = Instant::now();
            post.run(&mut ir).await?;
            stages.post_ms = ms_since(post_started);
            return Ok(self.store_finished(
                cache_key,
                finish_with_lineage(ir, &options, stamp.as_ref(), &stages)?,
            ));
        }
        let mut lazy_stamp: Option<crate::pipeline::lineage::LineageStamp> = None;
        let mut archive_failures: Vec<String> = Vec::new();
        let has_prebuilt = parts.iter().any(|p| p.prebuilt.is_some());
        let offline = ctx.provider.name() == crate::provider::offline::OFFLINE_PROVIDER;
        // Speakers of a transcript, for reading its cue text offline with a schema.
        let speakers = if offline && parts.iter().any(|p| p.restates_prebuilt) {
            crate::pipeline::transcript::speakers(&parts)
        } else {
            Vec::new()
        };
        let attachment_docs: Vec<(String, String)> = parts
            .iter_mut()
            .flat_map(|p| std::mem::take(&mut p.attachments))
            .collect();
        let mut irs = Vec::with_capacity(n_parts);
        for (i, mut part) in parts.into_iter().enumerate() {
            // A file inside an archive is named in logs and prompts by its own path.
            let mut part_ctx = ctx.clone();
            if let Some(f) = &part.file {
                part_ctx.filename = f.clone();
            }
            if let Some(d) = crate::pipeline::diagram::context_for(&part_ctx, &part.input) {
                part_ctx = d;
            }
            let prebuilt = match (&user_schema, part.restates_prebuilt && offline) {
                // A transcript's cue text is already each `Utterance.text`: offline without
                // a schema there is nothing to read it with, and nothing is lost.
                (None, true) => {
                    info!(
                        chunks = part.input.chunks.len(),
                        "offline: transcript text kept on the utterances; not read without a schema"
                    );
                    continue;
                }
                // With one, the schema's types and relations are matched in each cue.
                (Some(s), true) => Some(crate::pipeline::transcript::offline_facts(
                    &part, s, &speakers,
                )),
                _ => part.prebuilt.take(),
            };
            let deterministic = prebuilt.is_some();
            // Offline there is no vision model: pictures beside text are skipped, not fatal.
            if !deterministic
                && n_parts > 1
                && part.file.is_none()
                && part.input.modality == crate::ir::Modality::Image
                && ctx.provider.name() == crate::provider::offline::OFFLINE_PROVIDER
            {
                let n = part.input.chunks.len();
                warn!(
                    images = n,
                    "offline: embedded pictures skipped; no vision model"
                );
                archive_failures.push(format!(
                    "{n} embedded picture{} (charts, diagrams, photos) skipped: offline mode has no vision model",
                    if n == 1 { "" } else { "s" }
                ));
                continue;
            }
            // Read before the part's facts are, for the same reason as a single part.
            let repairs = table_warning(&part, deterministic);
            let _ = watch.take_models();
            let mut ir = match prebuilt {
                Some(p) => crate::pipeline::deterministic::prebuilt_ir(
                    p,
                    &options,
                    user_schema.as_ref(),
                    strategy.name(),
                    ctx.provider.name(),
                    &part_ctx.filename,
                ),
                None => match strategy.extract(&part.input, &options, &part_ctx).await {
                    Ok(mut ir) => {
                        crate::pipeline::direction::check(
                            strategy.as_ref(),
                            &part.input,
                            &options,
                            &part_ctx,
                            &mut ir,
                        )
                        .await?;
                        ir
                    }
                    // One unreadable file does not sink the rest of an archive, and prose
                    // a model could not read (offline) keeps the facts read without one.
                    Err(e) if n_parts > 1 && (part.file.is_some() || has_prebuilt) => {
                        let f = part
                            .file
                            .clone()
                            .unwrap_or_else(|| part_ctx.filename.clone());
                        warn!(file = %f, error = %e, "archive file skipped: extraction failed");
                        archive_failures.append(&mut part.warnings);
                        archive_failures.push(format!("{f}: not extracted ({e})"));
                        continue;
                    }
                    Err(e) => return Err(e),
                },
            };
            crate::pipeline::nary::apply(&part.input, &mut ir, user_schema.is_some());
            if user_schema.is_some() && !deterministic {
                let unread = crate::pipeline::schema_driven::record_table::unread_tables(
                    &part_ctx.filename,
                    &part.input,
                    &ir,
                );
                ir.meta.warnings.extend(unread);
            }
            if lazy_lineage {
                lazy_stamp = Some(crate::pipeline::lineage::LineageStamp::for_ir(
                    &ir,
                    &content_hash,
                    strategy.name(),
                    watch.take_models(),
                    deterministic,
                ));
            } else {
                crate::pipeline::lineage::stamp(
                    &mut ir,
                    &content_hash,
                    strategy.name(),
                    watch.take_models(),
                    deterministic,
                );
            }
            if let Some(map) = &part.locator {
                map.apply(&mut ir);
            }
            if let Some(f) = &part.file {
                name_file(&mut ir, f);
            }
            // Facts read without a model already carry their table's repairs, named after
            // the table: the same repairs are not reported twice.
            if let Some(w) = repairs {
                let body = w.rsplit("table: ").next().unwrap_or(&w);
                if !ir.meta.warnings.iter().any(|x| x.contains(body)) {
                    ir.meta.warnings.push(w);
                }
            }
            if !part.warnings.is_empty() {
                ir.meta.partial = true;
                ir.meta.warnings.append(&mut part.warnings);
            }
            ir.meta.warnings.append(&mut part.notes);
            // Later parts reuse the schema the first one used or induced.
            if options.ontology_schema.is_none() && i + 1 < n_parts && !deterministic {
                options.ontology_schema = Some(ir.schema.clone());
            }
            if n_parts > 1 {
                info!(
                    part = i + 1,
                    parts = n_parts,
                    modality = part.input.modality.as_str(),
                    entities = ir.entities.len(),
                    "document part extracted"
                );
            }
            irs.push(ir);
        }
        let merged = if user_schema.is_some() {
            crate::ir::merge_parts_with_schema(irs)
        } else {
            crate::ir::merge_parts(irs)
        };
        let ir = match merged {
            Some(mut ir) if !attachment_docs.is_empty() => {
                link_attachments(&mut ir, &attachment_docs);
                Some(ir)
            }
            ir => ir,
        };
        let mut ir = match ir {
            Some(ir) => ir,
            None if !archive_failures.is_empty() => {
                return Err(EngineError::InvalidMedia(format!(
                    "no file of the archive could be extracted: {}",
                    archive_failures.join("; ")
                )))
            }
            None => return Err(EngineError::Internal("no input parts".to_string())),
        };
        if !archive_failures.is_empty() {
            ir.meta.partial = true;
            ir.meta.warnings.extend(archive_failures);
        }
        #[cfg(feature = "documents")]
        if n_parts > 1 {
            crate::preprocess::media::collapse_location_warnings(&mut ir.meta.warnings);
        }
        mark_cut_off(&mut ir, watch.cut_off());
        stages.strategy_ms = ms_since(strategy_started);
        let post_started = Instant::now();
        post.run(&mut ir).await?;
        stages.post_ms = ms_since(post_started);
        Ok(self.store_finished(
            cache_key,
            finish_with_lineage(ir, &options, lazy_stamp.as_ref(), &stages)?,
        ))
    }

    /// Caches a serialized result and hands it back.
    fn store(&self, cache_key: String, serialized: Bytes) -> Bytes {
        if self.cache.enabled() && !cache_key.is_empty() {
            self.cache.insert(cache_key, serialized.clone());
        }
        serialized
    }

    /// Caches a finished result as is and, when one was asked for, its loss report under
    /// [`loss_report_key`]; hands the result back with the report in `meta.loss_report`.
    fn store_finished(&self, cache_key: String, finished: Finished) -> Bytes {
        if finished.streamed {
            return finished.bytes;
        }
        let Some(report) = finished.report else {
            return self.store(cache_key, finished.bytes);
        };
        let report = serde_json::to_value(&report).unwrap_or(Value::Null);
        if self.cache.enabled() && !cache_key.is_empty() {
            self.cache.insert(
                loss_report_key(&cache_key),
                Bytes::from(serde_json::to_vec(&report).unwrap_or_default()),
            );
        }
        let bytes = self.store(cache_key, finished.bytes);
        let raw = serde_json::to_vec(&report).unwrap_or_default();
        if let Some(out) =
            json_bytes::edit_meta(&bytes, &[MetaEdit::Set("loss_report", &raw)], true)
        {
            return Bytes::from(out);
        }
        warn!("loss report attached through a JSON tree: the result's meta is not an object");
        let Ok(mut v) = serde_json::from_slice::<Value>(&bytes) else {
            return bytes;
        };
        attach_loss_report(&mut v, report);
        Bytes::from(serde_json::to_vec(&v).unwrap_or_default())
    }

    /// Submits an async job backed by a spooled file on disk.
    pub async fn submit_spooled_job(
        self: &Arc<Self>,
        spool_path: PathBuf,
        filename: String,
        content_type: Option<String>,
        options: ExtractionOptions,
    ) -> Result<JobStatus> {
        let precheck = (|| -> Result<()> {
            options.validate()?;
            let provider_name = options.provider.as_ref().and_then(|p| p.name.as_deref());
            self.providers.read().unwrap().get(provider_name)?;
            self.strategies
                .read()
                .unwrap()
                .get(&options.extraction_strategy)?;
            self.verifiers.read().unwrap().get(&options.verifier)?;
            Ok(())
        })();
        if let Err(e) = precheck {
            crate::jobs::remove_spool_file(Some(spool_path));
            return Err(e);
        }

        let job_id = Uuid::new_v4().to_string();
        let (status, mut cancel_rx) = match self
            .jobs
            .create_job(job_id.clone(), spool_path.clone(), options.output_format)
            .await
        {
            Ok(pair) => pair,
            Err(e) => {
                if matches!(e, EngineError::TooManyRequests(_)) {
                    self.metrics
                        .jobs_rejected
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                crate::jobs::remove_spool_file(Some(spool_path));
                return Err(e);
            }
        };
        self.metrics
            .jobs_submitted
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let engine = Arc::clone(self);
        let jid = job_id.clone();
        let guard_engine = Arc::clone(self);
        let guard_jid = job_id.clone();

        let worker = async move {
            let sem = engine.jobs.worker_semaphore();
            let _permit = tokio::select! {
                _ = &mut cancel_rx => {
                    engine.metrics.jobs_cancelled.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    crate::jobs::remove_spool_file(Some(spool_path));
                    return;
                }
                p = sem.acquire_owned() => match p {
                    Ok(permit) => permit,
                    Err(_) => {
                        engine.metrics.jobs_failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        engine.jobs.fail_job(&jid, "worker pool closed".to_string()).await;
                        return;
                    }
                }
            };

            engine
                .jobs
                .update_progress(
                    &jid,
                    JobState::Preprocessing,
                    0.2,
                    "reading spooled media and preprocessing",
                )
                .await;

            let data = match tokio::fs::read(&spool_path).await {
                Ok(b) => Bytes::from(b),
                Err(e) => {
                    engine
                        .metrics
                        .jobs_failed
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    engine
                        .jobs
                        .fail_job(&jid, format!("failed to read spool file: {e}"))
                        .await;
                    return;
                }
            };

            if cancel_rx.try_recv().is_ok() {
                engine
                    .metrics
                    .jobs_cancelled
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                crate::jobs::remove_spool_file(Some(spool_path));
                return;
            }

            engine
                .jobs
                .update_progress(
                    &jid,
                    JobState::Extracting,
                    0.55,
                    "running ontology extraction pipeline",
                )
                .await;

            let work = engine.extract_internal(
                Payload::One(data),
                filename,
                content_type,
                options,
                false,
                None,
            );
            let outcome = tokio::select! {
                _ = &mut cancel_rx => {
                    engine.metrics.jobs_cancelled.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    crate::jobs::remove_spool_file(Some(spool_path));
                    return;
                }
                res = work => res,
            };

            match outcome {
                Ok(bytes) => {
                    engine
                        .jobs
                        .update_progress(
                            &jid,
                            JobState::Merging,
                            0.9,
                            "finalizing and serializing ontology",
                        )
                        .await;
                    engine
                        .metrics
                        .jobs_completed
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    engine.jobs.complete_job_bytes(&jid, bytes).await;
                }
                Err(e) => {
                    engine
                        .metrics
                        .jobs_failed
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    engine.jobs.fail_job(&jid, e.to_string()).await;
                }
            }
        };
        // Extraction panics come back from `extract_internal` as errors; this catches one
        // anywhere else in the worker, so the job still ends `failed`, frees its spool
        // file and its queue slot, and is reaped by the TTL.
        tokio::spawn(async move {
            if AssertUnwindSafe(worker).catch_unwind().await.is_err() {
                let metrics = &guard_engine.metrics;
                metrics
                    .panics_caught
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                metrics
                    .jobs_failed
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                error!(job = %guard_jid, "job worker panicked; job marked failed");
                guard_engine
                    .jobs
                    .fail_job(
                        &guard_jid,
                        "engine bug: the job worker crashed; please report it".to_string(),
                    )
                    .await;
            }
        });

        Ok(status)
    }

    pub fn spawn_ttl_reaper(self: &Arc<Self>, interval_secs: u64) -> tokio::task::JoinHandle<()> {
        let jobs = self.jobs.clone();
        tokio::spawn(async move {
            let mut ticker =
                tokio::time::interval(std::time::Duration::from_secs(interval_secs.max(1)));
            loop {
                ticker.tick().await;
                jobs.cleanup_expired().await;
            }
        })
    }
}

/// What an input is, for a panic report: the file extension, else the declared media
/// type, else `unknown`. Never the file name or content.
fn input_kind(filename: &str, content_type: Option<&str>) -> String {
    let ext = std::path::Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty() && e.len() <= 12 && e.bytes().all(|b| b.is_ascii_alphanumeric()));
    if let Some(ext) = ext {
        return format!(".{}", ext.to_ascii_lowercase());
    }
    content_type
        .map(|c| c.split(';').next().unwrap_or("").trim())
        .filter(|c| !c.is_empty() && c.len() <= 80 && c.bytes().all(|b| b.is_ascii_graphic()))
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "unknown".to_string())
}

/// What reading the part's table repaired or left out, the same for every strategy: CSV/TSV
/// repairs, and (for a table a strategy read) nested values a cell cannot hold. Facts read
/// without a model (`deterministic`) only get the CSV/TSV repairs: a nested document read
/// as a tree keeps its nested values. A part of a larger input says which sheet or
/// archived file it was.
fn table_warning(part: &crate::preprocess::LocatedInput, deterministic: bool) -> Option<String> {
    if part.input.modality != crate::ir::Modality::Text || part.prebuilt.is_some() {
        return None;
    }
    let text = crate::pipeline::grounded_v5::borrow_full_text(&part.input);
    let mime = &part.input.detected_mime;
    let mut warning = if deterministic {
        let w = crate::pipeline::grounded_v2::structured::csv_warning(&text, mime)?;
        // A nested document read as a tree was never split into CSV cells.
        if crate::schema::tree_induce::is_tree_text(&text, mime) {
            return None;
        }
        w
    } else {
        crate::pipeline::grounded_v2::structured::table_warning(&text, mime)?
    };
    if let Some(sheet) = part
        .locator
        .as_ref()
        .and_then(|l| l.spans.first())
        .and_then(|(_, _, loc)| loc.sheet.as_deref())
    {
        warning.push_str(&format!(" (sheet {sheet})"));
    }
    if let Some(file) = &part.file {
        warning = format!("{file}: {warning}");
    }
    warn!("{warning}");
    Some(warning)
}

/// What every result goes through after its strategy: the evidence verifier, layered
/// verification (`L0`..`L4`), and the source's hash, the same for every strategy and every part.
struct Post<'a> {
    encoding: Option<oa_charset::Decision>,
    encoding_warnings: &'a [String],
    verifier: &'a dyn Verifier,
    source_text: &'a [String],
    source_blake3: &'a str,
    strategy: &'a str,
    schema: Option<&'a crate::schema::OntologySchema>,
    verification_level: Option<crate::schema::VerificationLevel>,
    verification_policy: Option<crate::schema::VerificationPolicy>,
}

impl Post<'_> {
    async fn run(&self, ir: &mut crate::ir::OntologyIR) -> Result<()> {
        let models: Vec<String> = ir
            .entities
            .iter()
            .find_map(|e| e.lineage.as_ref().map(|l| l.models.clone()))
            .unwrap_or_else(|| vec![ir.meta.model_used.clone()]);
        let base = crate::pipeline::lineage::base(self.source_blake3, self.strategy, models);
        crate::pipeline::verifier::apply(ir, self.verifier, self.source_text, &base).await?;
        if let Some(level) = self.verification_level {
            let policy = self
                .verification_policy
                .unwrap_or(crate::schema::VerificationPolicy::Hold);
            // L4 removes an entity that breaks a rule. One relation too many is the
            // relation's fault: it is held first, so its entity stays.
            if let Some(schema) = self
                .schema
                .filter(|_| level >= crate::schema::VerificationLevel::L4)
            {
                crate::pipeline::fact_status::settle(ir);
                crate::pipeline::relation_counts::settle(ir, schema);
            }
            let joined_source = self.source_text.join("\n");
            crate::pipeline::evidence_levels::apply_verification(
                ir,
                self.schema,
                &joined_source,
                level,
                policy,
            );
        }
        ir.meta.source_blake3 = Some(self.source_blake3.to_string());
        ir.source.blake3 = Some(self.source_blake3.to_string());
        if let Some(d) = self.encoding {
            ir.meta.source_encoding = Some(d.name().to_string());
            ir.meta.source_encoding_method = Some(d.method.as_str().to_string());
        }
        for w in self.encoding_warnings {
            if !ir.meta.warnings.contains(w) {
                warn!(warning = %w, "input encoding was a close call");
                ir.meta.warnings.push(w.clone());
            }
        }
        Ok(())
    }
}

/// Cache key of the loss report of the result cached under `cache_key`.
fn loss_report_key(cache_key: &str) -> String {
    format!("{cache_key}+loss_report")
}

/// A cached result as a cache hit: `meta.cache_hit` true, `meta.elapsed_ms` 0, and the
/// cached loss report at `meta.loss_report`, spliced into the bytes without a `Value` tree.
fn mark_cache_hit(cached: &[u8], report: Option<&[u8]>) -> Result<Bytes> {
    let mut edits = vec![
        MetaEdit::Set("cache_hit", b"true"),
        MetaEdit::Set("elapsed_ms", b"0"),
    ];
    if let Some(out) = json_bytes::edit_meta(cached, &edits, false) {
        let out = match report {
            Some(r) => {
                edits.clear();
                edits.push(MetaEdit::Set("loss_report", r));
                json_bytes::edit_meta(&out, &edits, true).unwrap_or(out)
            }
            None => out,
        };
        return Ok(Bytes::from(out));
    }
    warn!("cache hit marked through a JSON tree: the cached result's meta is not an object");
    let mut v: Value = serde_json::from_slice(cached)
        .map_err(|e| EngineError::Internal(format!("cached result is not valid JSON: {e}")))?;
    if let Some(meta) = v.get_mut("meta").and_then(|m| m.as_object_mut()) {
        meta.insert("cache_hit".to_string(), Value::Bool(true));
        meta.insert("elapsed_ms".to_string(), Value::from(0u64));
    }
    if let Some(report) = report.and_then(|r| serde_json::from_slice(r).ok()) {
        attach_loss_report(&mut v, report);
    }
    Ok(Bytes::from(serde_json::to_vec(&v).unwrap_or_default()))
}

/// Puts `report` at `meta.loss_report` of a result.
fn attach_loss_report(v: &mut Value, report: Value) {
    let Some(obj) = v.as_object_mut() else { return };
    let meta = obj
        .entry("meta")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if let Some(meta) = meta.as_object_mut() {
        meta.insert("loss_report".to_string(), report);
    }
}

/// When a run started and how long its stages took: `meta.elapsed_ms` is the time from
/// the start to serialization, and every stage is logged once the result is written.
/// The run also carries the sink its result is streamed into, if any.
#[derive(Clone)]
struct Stages {
    started: Instant,
    induce_ms: u64,
    strategy_ms: u64,
    post_ms: u64,
    sink: Option<SharedSink>,
}

impl Stages {
    fn new(sink: Option<SharedSink>) -> Self {
        Self {
            started: Instant::now(),
            induce_ms: 0,
            strategy_ms: 0,
            post_ms: 0,
            sink,
        }
    }

    /// Runs schema induction without a model and adds its time.
    fn induce<T>(&mut self, f: impl FnOnce() -> T) -> T {
        let t = Instant::now();
        let out = f();
        self.induce_ms += ms_since(t);
        out
    }
}

fn ms_since(t: Instant) -> u64 {
    t.elapsed().as_millis() as u64
}

/// A serialized result and, when the options ask for one, its loss report.
struct Finished {
    bytes: Bytes,
    report: Option<crate::serializer::loss_report::LossReport>,
    /// The result went to the run's [`OutputSink`]; `bytes` is empty.
    streamed: bool,
}

/// Where [`OntologyEngine::extract_sync_json_into`] writes a result while it serializes
/// it, as a reader opens it ([`crate::serializer::Layout::Raw`]): the JSON document, a
/// text format's own text, or `neo4j_csv`'s files into [`OutputSink::shared_dir`].
pub struct OutputSink {
    writer: Box<dyn std::io::Write + Send>,
    /// The folder `neo4j_csv` writes its files into.
    dir: Option<std::path::PathBuf>,
    written: Option<json_bytes::Summary>,
    failed: Option<std::io::Error>,
}

/// An [`OutputSink`] the caller keeps a handle to, to read [`OutputSink::written`].
pub type SharedSink = Arc<std::sync::Mutex<OutputSink>>;

impl OutputSink {
    pub fn shared(writer: Box<dyn std::io::Write + Send>) -> SharedSink {
        Arc::new(std::sync::Mutex::new(Self {
            writer,
            dir: None,
            written: None,
            failed: None,
        }))
    }

    /// A sink for `neo4j_csv`, whose four files go into `dir` (created when missing).
    pub fn shared_dir(dir: std::path::PathBuf) -> SharedSink {
        Arc::new(std::sync::Mutex::new(Self {
            writer: Box::new(std::io::sink()),
            dir: Some(dir),
            written: None,
            failed: None,
        }))
    }

    /// Counts and `meta` flags of the result written to this sink, once one was.
    pub fn written(&self) -> Option<&json_bytes::Summary> {
        self.written.as_ref()
    }

    /// Takes [`Self::written`] out.
    pub fn take_written(&mut self) -> Option<json_bytes::Summary> {
        self.written.take()
    }

    /// The write error that ended the run, for the caller to report as it is.
    pub fn take_error(&mut self) -> Option<std::io::Error> {
        self.failed.take()
    }
}

/// Writes after the result (a closing newline) go to the same writer.
impl std::io::Write for OutputSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.writer.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.writer.flush()
    }
}

/// Steps every strategy's result goes through, then serialization: known entities, fact
/// statuses of ended facts, schema.org IRIs for common types and the caller's source
/// tags, applied once here so they work the same for every strategy. `lineage` stamps
/// facts that have none while a property graph is written.
fn finish_with_lineage(
    ir: crate::ir::OntologyIR,
    options: &ExtractionOptions,
    lineage: Option<&crate::pipeline::lineage::LineageStamp>,
    stages: &Stages,
) -> Result<Finished> {
    let mut ir = prepare(ir, options);
    if let Some(slot) = &options.ir_out {
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(ir.clone());
        }
    }
    ir.meta.elapsed_ms = ms_since(stages.started);
    let elapsed_ms = ir.meta.elapsed_ms;
    // The report reads the IR as it is written, so a copy is kept only when asked for.
    let snapshot = options.loss_report.then(|| ir.clone());
    let serialize_started = Instant::now();
    let sink = stages.sink.as_ref().filter(|_| snapshot.is_none());
    if let Some(sink) = sink {
        let written = json_bytes::Summary {
            entities: ir.entities.len(),
            relations: ir.relations.len(),
            partial: ir.meta.partial,
            warnings: ir.meta.warnings.clone(),
            route: ir.meta.route.clone(),
            has_loss_report: false,
        };
        let mut guard = sink
            .lock()
            .map_err(|_| EngineError::Internal("output sink poisoned".to_string()))?;
        let format = options.output_format;
        let res = match guard.dir.clone() {
            Some(dir) if format == crate::schema::OutputFormat::Neo4jCsv => {
                crate::serializer::write_neo4j_files(ir, &dir)
            }
            _ => {
                let mut out = std::io::BufWriter::with_capacity(1 << 16, &mut guard.writer);
                let res = crate::serializer::write_ir(
                    ir,
                    format,
                    options.base_iri.as_deref(),
                    aom_options(options),
                    lineage.filter(|_| format == crate::schema::OutputFormat::PropertyGraph),
                    crate::serializer::Layout::Raw,
                    &mut out,
                )
                .and_then(|_| std::io::Write::flush(&mut out));
                drop(out);
                res
            }
        };
        if let Err(e) = res {
            warn!(error = %e, "streamed result could not be written");
            let msg = format!("cannot write the result: {e}");
            guard.failed = Some(e);
            return Err(EngineError::Internal(msg));
        }
        guard.written = Some(written);
        info!(
            format = options.output_format.as_str(),
            elapsed_ms,
            induce_ms = stages.induce_ms,
            strategy_ms = stages.strategy_ms,
            post_ms = stages.post_ms,
            serialize_ms = ms_since(serialize_started),
            streamed = true,
            peak_rss_mb = crate::metrics::peak_rss_bytes() / (1024 * 1024),
            "extraction stages timed"
        );
        return Ok(Finished {
            bytes: Bytes::new(),
            report: None,
            streamed: true,
        });
    }
    let bytes = serialize_prepared(ir, options, lineage);
    info!(
        format = options.output_format.as_str(),
        elapsed_ms,
        induce_ms = stages.induce_ms,
        strategy_ms = stages.strategy_ms,
        post_ms = stages.post_ms,
        serialize_ms = ms_since(serialize_started),
        bytes = bytes.len(),
        peak_rss_mb = crate::metrics::peak_rss_bytes() / (1024 * 1024),
        "extraction stages timed"
    );
    let report = snapshot.map(|ir| {
        let output: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        crate::serializer::loss_report::compute_loss_report(&ir, options.output_format, &output)
    });
    if let Some(r) = &report {
        info!(
            format = r.format.as_str(),
            lossless = r.lossless,
            locators_kept = r.provenance_locators.kept,
            locators_total = r.provenance_locators.total,
            evidence_kept = r.provenance_evidence.kept,
            evidence_total = r.provenance_evidence.total,
            "loss report attached"
        );
    }
    Ok(Finished {
        bytes,
        report,
        streamed: false,
    })
}

fn prepare(mut ir: crate::ir::OntologyIR, options: &ExtractionOptions) -> crate::ir::OntologyIR {
    if !options.known_entities.is_empty() {
        crate::ir::known::apply_known_entities(&mut ir, &options.known_entities);
    }
    // A known-entity rename can put two individuals one class declares different onto one
    // entity. Say so after that rename. The entity stays; only a schema that states the
    // rule pays for the check.
    if ir.schema.constraints.iter().any(|c| {
        crate::schema::ConstraintKind::parse(&c.kind)
            == Some(crate::schema::ConstraintKind::DifferentFrom)
    }) {
        for v in crate::pipeline::validator::validate_graph(
            &ir.schema,
            ir.meta.schema_mode,
            &ir.entities,
            &ir.relations,
        ) {
            if v.code == "CONSTRAINT_DIFFERENT_FROM" && !ir.meta.warnings.contains(&v.message) {
                ir.meta.warnings.push(v.message);
            }
        }
    }
    // After known entities, which may rename ids: ends point at the ids written out.
    crate::ir::resolve_held_ends(&mut ir);
    // A relation or entity version that ended where a newer one of its key starts is
    // superseded, whatever strategy read it.
    crate::pipeline::fact_status::settle(&mut ir);
    // Counts the facts that hold now, over every part. Entity typing states no relations.
    if let (Some(schema), None) = (&options.ontology_schema, &options.entity_typing) {
        crate::pipeline::relation_counts::settle(&mut ir, schema);
    }
    if options.current_only {
        if options.output_format == crate::schema::OutputFormat::PropertyGraph {
            crate::pipeline::fact_status::keep_current(&mut ir);
        } else {
            warn!(
                format = options.output_format.as_str(),
                "current_only ignored: it applies to property_graph only"
            );
            let note = format!(
                "current_only applies to property_graph only; {} keeps superseded and retracted facts",
                options.output_format.as_str()
            );
            if !ir.meta.warnings.contains(&note) {
                ir.meta.warnings.push(note);
            }
        }
    }
    crate::schema::vocab::link_iris(&mut ir.schema);
    for w in &options.schema_warnings {
        if !ir.meta.warnings.contains(w) {
            ir.meta.warnings.push(w.clone());
        }
    }
    if options.schema_derived_from.is_some() {
        ir.meta.schema_derived_from = options.schema_derived_from.clone();
    }
    if options.schema_not_exported.is_some() {
        ir.meta.schema_not_exported = options.schema_not_exported.clone();
    }
    if !options.schema_contradictions.is_empty() {
        ir.meta.schema_contradictions = options.schema_contradictions.clone();
    }
    crate::schema::property_rules::apply(
        &mut ir.meta.warnings,
        &mut ir.meta.property_rule_added,
        &options.property_rule_added,
        &ir.schema,
    );
    if !options.source_tags.is_empty() {
        ir.meta.source_tags = options.source_tags.clone();
        ir.source.tags = options.source_tags.clone();
    }
    if let Some(uri) = options
        .source_uri
        .as_deref()
        .or_else(|| options.source_tags.get("uri").map(String::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        ir.source.uri = Some(uri.to_string());
    }
    ir
}

fn serialize_prepared(
    ir: crate::ir::OntologyIR,
    options: &ExtractionOptions,
    lineage: Option<&crate::pipeline::lineage::LineageStamp>,
) -> Bytes {
    if let Some(stamp) = lineage {
        if options.output_format == crate::schema::OutputFormat::PropertyGraph {
            return Bytes::from(
                crate::serializer::property_graph::to_vec_consuming_with_lineage(ir, Some(stamp)),
            );
        }
    }
    Bytes::from(serialize_ir_bytes_consuming_with_options(
        ir,
        options.output_format,
        options.base_iri.as_deref(),
        aom_options(options),
    ))
}

/// The `auto_ontology_mcp` batch options a request asks for.
fn aom_options(
    options: &ExtractionOptions,
) -> crate::serializer::auto_ontology_mcp::AomSerializeOptions {
    crate::serializer::auto_ontology_mcp::AomSerializeOptions {
        on_conflict: options.on_conflict.unwrap_or_default(),
        create_missing_refs: options.create_missing_refs.unwrap_or(true),
    }
}

/// What a result depends on beyond the content, schema, strategy, provider, model and
/// format: every option ([`ExtractionOptions::cache_digest`]), the upload's name, its
/// declared and detected types, and the verifier that judged its facts.
fn request_cache_key(
    options: &ExtractionOptions,
    filename: &str,
    content_type: Option<&str>,
    detected_mime: &str,
    verifier: &str,
) -> String {
    let mut h = blake3::Hasher::new();
    for field in [
        options.cache_digest().as_str(),
        filename,
        content_type.unwrap_or(""),
        detected_mime,
        verifier,
    ] {
        h.update(&(field.len() as u64).to_le_bytes());
        h.update(field.as_bytes());
    }
    h.finalize().to_hex().to_string()
}

/// Source code is known by its file name only: an upload of `app.py` sent without a
/// type (or as `application/octet-stream`) gets the type its extension names.
fn structured_type_from_name(content_type: Option<String>, filename: &str) -> Option<String> {
    let generic = content_type.as_deref().is_none_or(|c| {
        let c = c
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        c.is_empty() || c == "application/octet-stream" || c == "binary/octet-stream"
    });
    if !generic {
        return content_type;
    }
    #[cfg(feature = "documents")]
    if let Some(mime) = crate::cli::content_type_for(std::path::Path::new(filename))
        .filter(|m| oa_convert::Kind::from_mime(m).is_some())
    {
        tracing::debug!(
            file = filename,
            mime,
            "content type taken from the file extension"
        );
        return Some(mime.to_string());
    }
    let _ = filename;
    content_type
}

/// Offline without a schema, prose has nothing to read it: when the input also holds
/// facts or tables (an e-mail's body beside its graph and attached CSV, a note in a ZIP
/// of tables), its prose parts are skipped with a warning and the rest is read, tables
/// included. Their warnings move to a kept part.
/// Notes on every text part that holds text tables other than Markdown pipe tables
/// (MySQL, psql, ASCII box, Org, reST, GFM without outer pipes, fixed-width): which
/// shapes were read, how many, and the border, prompt and footer lines skipped. The note
/// goes to `meta.warnings` without making the result partial, with or without a schema.
/// Text tables beside prose are read only when `carve` (offline, no schema) cuts them out;
/// otherwise a model reads that prose whole and nothing is noted.
fn note_text_tables(parts: &mut [crate::preprocess::LocatedInput], carve: bool) {
    for p in parts.iter_mut() {
        if p.prebuilt.is_some() || p.input.modality != crate::ir::Modality::Text {
            continue;
        }
        let text = crate::pipeline::grounded_v5::borrow_full_text(&p.input);
        let Some(note) =
            crate::pipeline::grounded_v2::structured::text_tables::summary(&text, carve)
        else {
            continue;
        };
        drop(text);
        let note = match &p.file {
            Some(f) => format!("{f}: {note}"),
            None => note,
        };
        info!("{note}");
        p.notes.push(note);
    }
}

fn skip_offline_prose(parts: &mut Vec<crate::preprocess::LocatedInput>, upload: &str) {
    // A transcript's cue text restates its facts and is skipped later without a warning.
    let reads_offline = |p: &crate::preprocess::LocatedInput| {
        p.restates_prebuilt || crate::schema::table_induce::reads_offline(p)
    };
    let prose = parts.iter().filter(|p| !reads_offline(p)).count();
    if prose == 0 || prose == parts.len() {
        return;
    }
    let mut moved: Vec<String> = Vec::new();
    parts.retain_mut(|p| {
        if reads_offline(p) {
            return true;
        }
        let f = p.file.clone().unwrap_or_else(|| upload.to_string());
        warn!(file = %f, chunks = p.input.chunks.len(), "offline: prose skipped; no model to read it");
        moved.append(&mut p.warnings);
        moved.push(format!(
            "{f}: prose not read (offline mode has no model; pass --schema to read it)"
        ));
        false
    });
    if let Some(first) = parts.first_mut() {
        moved.append(&mut first.warnings);
        first.warnings = moved;
    }
}

/// Links every fact read from an e-mail attachment to that attachment's `Document`
/// entity with `CONTAINS`. `docs` holds `(file, id)` pairs; a fact belongs to the
/// attachment whose file is the longest one that names or contains its own file
/// (`fwd.eml/globex.eml/orders.csv` belongs to `orders.csv` inside `globex.eml`).
fn link_attachments(ir: &mut crate::ir::OntologyIR, docs: &[(String, String)]) {
    let ids: std::collections::HashSet<&str> = ir.entities.iter().map(|e| e.id.as_str()).collect();
    let mut links: Vec<crate::ir::Relation> = Vec::new();
    for e in &ir.entities {
        let best = e
            .provenance
            .iter()
            .filter_map(|p| {
                let f = p.doc.file.as_deref()?;
                docs.iter()
                    .filter(|(path, id)| {
                        *id != e.id
                            && (f == path
                                || f.strip_prefix(path.as_str())
                                    .is_some_and(|r| r.starts_with('/')))
                    })
                    .max_by_key(|(path, _)| path.len())
                    .map(|d| (d, p))
            })
            .max_by_key(|((path, _), _)| path.len());
        let Some(((_, doc), prov)) = best else {
            continue;
        };
        if !ids.contains(doc.as_str()) {
            continue;
        }
        links.push(crate::ir::Relation {
            roles: Default::default(),
            lineage: Default::default(),
            status: None,
            retracted_reason: None,
            id: crate::ir::stable_relation_id("CONTAINS", doc, &e.id),
            relation_type: "CONTAINS".to_string(),
            source_id: doc.clone(),
            target_id: e.id.clone(),
            properties: Default::default(),
            provenance: vec![prov.clone()],
            confidence: Some(1.0),
        });
    }
    info!(
        attachments = docs.len(),
        links = links.len(),
        "attachment facts linked to their documents"
    );
    ir.relations.extend(links);
}

/// Where the input sits in the user's Obsidian vault: what the CLI found on disk, else
/// `vault_root` with the input named by its path (relative to the vault, or absolute
/// inside it). A name outside the vault gets no context, so no `source.original`.
fn vault_of(
    options: &ExtractionOptions,
    filename: &str,
) -> Option<Arc<crate::config::VaultContext>> {
    if let Some(v) = &options.vault {
        return Some(v.clone());
    }
    let root = options
        .vault_root
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())?;
    let name = filename.replace('\\', "/");
    let root = root.replace('\\', "/");
    let root = root.trim_end_matches('/');
    let rel = if name.starts_with('/') || name.get(1..2) == Some(":") {
        name.strip_prefix(root)
            .and_then(|r| r.strip_prefix('/'))
            .map(str::to_string)
    } else {
        Some(name.trim_start_matches("./").to_string())
    };
    let rel = rel.filter(|r| {
        !r.is_empty() && !r.split('/').any(|s| s == "..") && r.split('/').all(|s| !s.is_empty())
    });
    match rel {
        Some(path) => {
            info!(vault = root, path = %path, "input named by its path in the vault");
            Some(Arc::new(crate::config::VaultContext {
                notes: None,
                path: Some(path),
                original: true,
            }))
        }
        None => {
            info!(vault = root, file = %filename, "input is not inside the vault; no source.original");
            None
        }
    }
}

/// Sets `file` on every locator of a part read from inside an archive.
fn name_file(ir: &mut crate::ir::OntologyIR, file: &str) {
    let set = |p: &mut crate::ir::Provenance| {
        if p.doc.file.is_none() {
            p.doc.file = Some(file.to_string());
        }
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
        if !ps.locator.starts_with(file) {
            ps.locator = format!("{file}, {}", ps.locator);
        }
    }
}

/// Marks a result partial when model replies were cut off at the output token limit.
fn mark_cut_off(ir: &mut crate::ir::OntologyIR, cut: usize) {
    if cut > 0 {
        ir.meta.partial = true;
        ir.meta
            .warnings
            .push(crate::provider::TruncationWatch::warning(cut));
    }
}

/// [`mark_cut_off`] for a result a strategy serialized itself.
fn mark_cut_off_json(json: Vec<u8>, cut: usize) -> Vec<u8> {
    if cut == 0 {
        return json;
    }
    let warning =
        serde_json::to_vec(&crate::provider::TruncationWatch::warning(cut)).unwrap_or_default();
    if let Some(out) = json_bytes::edit_meta(
        &json,
        &[
            MetaEdit::Set("partial", b"true"),
            MetaEdit::Push("warnings", &warning),
        ],
        false,
    ) {
        return out;
    }
    warn!("cut-off marked through a JSON tree: the strategy's meta is not an object");
    let Ok(mut v) = serde_json::from_slice::<Value>(&json) else {
        return json;
    };
    if let Some(meta) = v.get_mut("meta").and_then(Value::as_object_mut) {
        meta.insert("partial".into(), Value::Bool(true));
        let w = meta
            .entry("warnings")
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Some(a) = w.as_array_mut() {
            a.push(Value::String(crate::provider::TruncationWatch::warning(
                cut,
            )));
        }
    }
    serde_json::to_vec(&v).unwrap_or(json)
}
