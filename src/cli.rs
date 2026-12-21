//! Helpers behind the `ontology-anything` command line: content-type guessing,
//! schema loading, environment checks (`doctor`) and agent skill installation.

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::{debug, info};

use crate::config::EngineConfig;
use crate::error::{EngineError, Result};
use crate::schema::OntologySchema;

/// The agent skill shipped with the binary, so `skill install` works offline.
pub const SKILL_MD: &str = include_str!("../skills/ontology-anything/SKILL.md");
pub const SKILL_NAME: &str = "ontology-anything";

/// Every input file extension and its MIME type. Binary media and documents are still
/// detected by magic bytes later; this mostly tells text, CSV, Markdown, JSON and YAML
/// apart, marks `.eml` files as e-mail, and names the language of source files (code is
/// known by its extension only). Chat exports (Slack, Discord, KakaoTalk, WhatsApp) come
/// as `.json` or `.txt` and are recognized by their content.
pub const INPUT_EXTENSIONS: &[(&str, &str)] = &[
    ("txt", "text/plain"),
    ("log", "text/plain"),
    ("md", "text/markdown"),
    ("markdown", "text/markdown"),
    ("csv", "text/csv"),
    ("tsv", "text/tab-separated-values"),
    ("tab", "text/tab-separated-values"),
    ("json", "application/json"),
    ("jsonl", "application/x-ndjson"),
    ("ndjson", "application/x-ndjson"),
    ("yaml", "application/yaml"),
    ("yml", "application/yaml"),
    ("xml", "application/xml"),
    ("toml", "application/toml"),
    // RDF data: read as triples without a model (see `preprocess::rdf`). An `.owl` file
    // may be Turtle or RDF/XML; its content decides.
    ("ttl", "text/turtle"),
    ("nt", "application/n-triples"),
    ("nq", "application/n-quads"),
    ("trig", "application/trig"),
    ("jsonld", "application/ld+json"),
    ("rdf", "application/rdf+xml"),
    ("owl", "application/rdf+xml"),
    // Graph files: nodes and edges read without a model (see `preprocess::graph`). A
    // `.gml` file may be Graph Modelling Language or Geography Markup Language (XML);
    // its content decides.
    ("graphml", "application/graphml+xml"),
    ("gexf", "application/gexf+xml"),
    ("gml", "text/x-gml"),
    ("dot", "text/vnd.graphviz"),
    ("gv", "text/vnd.graphviz"),
    ("mmd", "text/vnd.mermaid"),
    ("mermaid", "text/vnd.mermaid"),
    ("html", "text/html"),
    ("htm", "text/html"),
    ("xhtml", "application/xhtml+xml"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("webp", "image/webp"),
    ("gif", "image/gif"),
    ("bmp", "image/bmp"),
    ("tif", "image/tiff"),
    ("tiff", "image/tiff"),
    ("pdf", "application/pdf"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("epub", "application/epub+zip"),
    ("hwp", "application/x-hwp"),
    ("hwpx", "application/hwp+zip"),
    ("eml", "message/rfc822"),
    ("odt", "application/vnd.oasis.opendocument.text"),
    ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
    ("odp", "application/vnd.oasis.opendocument.presentation"),
    ("rtf", "application/rtf"),
    ("doc", "application/msword"),
    ("xls", "application/vnd.ms-excel"),
    ("ppt", "application/vnd.ms-powerpoint"),
    ("msg", "application/vnd.ms-outlook"),
    ("zip", "application/zip"),
    ("tar", "application/x-tar"),
    ("tgz", "application/gzip"),
    // A single compressed file (`t.csv.gz`, `a.jsonl.zst`) is read as the file inside it,
    // whose type comes from the name without this extension (see `inner_content_type`).
    ("gz", "application/gzip"),
    ("zst", "application/zstd"),
    ("bz2", "application/x-bzip2"),
    ("xz", "application/x-xz"),
    ("sqlite", "application/vnd.sqlite3"),
    ("sqlite3", "application/vnd.sqlite3"),
    ("db", "application/vnd.sqlite3"),
    ("parquet", "application/vnd.apache.parquet"),
    ("avro", "application/vnd.apache.avro"),
    ("arrow", "application/vnd.apache.arrow.file"),
    ("feather", "application/vnd.apache.arrow.file"),
    ("ipc", "application/vnd.apache.arrow.file"),
    ("arrows", "application/vnd.apache.arrow.stream"),
    ("dbf", "application/x-dbf"),
    ("shp", "application/vnd.shp"),
    ("sav", "application/x-spss-sav"),
    ("zsav", "application/x-spss-sav"),
    ("dta", "application/x-stata-dta"),
    ("py", "text/x-python"),
    ("pyi", "text/x-python"),
    ("js", "text/javascript"),
    ("mjs", "text/javascript"),
    ("cjs", "text/javascript"),
    ("jsx", "text/javascript"),
    ("ts", "text/x-typescript"),
    ("tsx", "text/x-typescript"),
    ("mts", "text/x-typescript"),
    ("cts", "text/x-typescript"),
    ("rs", "text/x-rust"),
    ("go", "text/x-go"),
    ("java", "text/x-java"),
    ("c", "text/x-c"),
    ("h", "text/x-c"),
    ("cpp", "text/x-c++"),
    ("cc", "text/x-c++"),
    ("cxx", "text/x-c++"),
    ("hpp", "text/x-c++"),
    ("hh", "text/x-c++"),
    ("cs", "text/x-csharp"),
    ("kt", "text/x-kotlin"),
    ("kts", "text/x-kotlin"),
    ("swift", "text/x-swift"),
    ("sql", "application/sql"),
    ("ipynb", "application/x-ipynb+json"),
    ("ics", "text/calendar"),
    ("ical", "text/calendar"),
    ("vcf", "text/vcard"),
    ("vcard", "text/vcard"),
    ("geojson", "application/geo+json"),
    ("gpx", "application/gpx+xml"),
    ("kml", "application/vnd.google-earth.kml+xml"),
    ("mbox", "application/mbox"),
    ("rss", "application/rss+xml"),
    ("atom", "application/atom+xml"),
    ("bib", "application/x-bibtex"),
    ("vtt", "text/vtt"),
    ("srt", "application/x-subrip"),
    ("sbv", "text/x-sbv"),
    ("wav", "audio/wav"),
    ("mp3", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("ogg", "audio/ogg"),
    ("oga", "audio/ogg"),
    ("opus", "audio/ogg"),
    ("ogv", "video/ogg"),
    ("flac", "audio/flac"),
    ("mp4", "video/mp4"),
    ("m4v", "video/mp4"),
    ("mov", "video/quicktime"),
    ("webm", "video/webm"),
    ("mkv", "video/x-matroska"),
];

/// Guesses a MIME type from the file extension (any case), from [`INPUT_EXTENSIONS`].
pub fn content_type_for(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    INPUT_EXTENSIONS
        .iter()
        .find(|(e, _)| e.eq_ignore_ascii_case(ext))
        .map(|(_, m)| *m)
}

/// The type of the file inside a compressed one, from its double extension:
/// `t.csv.gz` → `text/csv`, `a.jsonl.zst` → `application/x-ndjson`. `None` for names
/// without a compression extension or whose inner extension is unknown (`data.gz`).
pub fn inner_content_type(path: &Path) -> Option<&'static str> {
    #[cfg(feature = "documents")]
    {
        let name = path.file_name()?.to_str()?;
        content_type_for(Path::new(oa_convert::compressed::inner_name(name)?))
    }
    #[cfg(not(feature = "documents"))]
    {
        let _ = path;
        None
    }
}

/// Files under `dir`, recursively and sorted, skipping hidden entries (names that start
/// with `.`) and symlinked folders. Each file comes with its MIME guess; `None` means
/// the extension is not a supported input.
pub fn walk_inputs(dir: &Path) -> Result<Vec<(PathBuf, Option<&'static str>)>> {
    fn visit(dir: &Path, out: &mut Vec<(PathBuf, Option<&'static str>)>) -> std::io::Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name();
            if name.to_string_lossy().starts_with('.') {
                debug!(path = %e.path().display(), "hidden entry skipped");
                continue;
            }
            let ft = e.file_type()?;
            let path = e.path();
            if ft.is_dir() {
                visit(&path, out)?;
            } else if ft.is_file() || (ft.is_symlink() && path.is_file()) {
                let ct = content_type_for(&path);
                out.push((path, ct));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    visit(dir, &mut out).map_err(|e| {
        EngineError::BadRequest(format!("cannot read folder {}: {e}", dir.display()))
    })?;
    Ok(out)
}

/// The environment variable auto-ontology-mcp reads the Obsidian vault folder from.
pub const VAULT_ENV: &str = "AUTO_ONTOLOGY_VAULT";

/// The Obsidian vault `input` is in: `explicit` (`--vault-root`), else
/// [`VAULT_ENV`] when that folder holds `input`. Both come back canonical. An explicit
/// vault that is not a folder is an error; one that does not hold `input` is kept, so
/// the caller can say why no `source.original` was written.
pub fn vault_root_for(explicit: Option<&Path>, input: &Path) -> Result<Option<PathBuf>> {
    if let Some(v) = explicit {
        let root = std::fs::canonicalize(v)
            .ok()
            .filter(|r| r.is_dir())
            .ok_or_else(|| {
                EngineError::BadRequest(format!("--vault-root {} is not a folder", v.display()))
            })?;
        return Ok(Some(root));
    }
    let Some(env) = std::env::var_os(VAULT_ENV).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let root = std::fs::canonicalize(PathBuf::from(env)).ok();
    let input = std::fs::canonicalize(input).ok();
    match (root, input) {
        (Some(r), Some(i)) if i.starts_with(&r) && r.is_dir() => {
            info!(vault = %r.display(), "{VAULT_ENV} holds the input; used as the vault");
            Ok(Some(r))
        }
        _ => Ok(None),
    }
}

/// `path` relative to `root` as a POSIX path, when `root` holds it.
pub fn path_in(root: &Path, path: &Path) -> Option<String> {
    let path = std::fs::canonicalize(path).ok()?;
    let rel = path.strip_prefix(root).ok()?;
    let s = rel.to_string_lossy().replace('\\', "/");
    (!s.is_empty()).then_some(s)
}

/// The Markdown notes under `root` (hidden folders such as `.obsidian/` and `.trash/`
/// skipped), as POSIX paths relative to it, sorted: what links in the vault resolve to.
pub fn vault_notes(root: &Path) -> Vec<String> {
    let notes: Vec<String> = walk_inputs(root)
        .unwrap_or_default()
        .into_iter()
        .filter(|(p, _)| is_note_file(p))
        .filter_map(|(p, _)| {
            p.strip_prefix(root)
                .ok()
                .map(|r| r.to_string_lossy().replace('\\', "/"))
        })
        .collect();
    info!(vault = %root.display(), notes = notes.len(), "vault notes listed");
    notes
}

/// True for a `.md` or `.markdown` file name.
pub fn is_note_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

/// True when the file at `path` is a Markdown note Obsidian would show with links or
/// frontmatter (see [`crate::preprocess::obsidian::looks_like_note`]).
pub fn is_obsidian_note(path: &Path) -> bool {
    #[cfg(feature = "documents")]
    {
        is_note_file(path)
            && std::fs::read(path).is_ok_and(|d| {
                std::str::from_utf8(&d).is_ok_and(crate::preprocess::obsidian::looks_like_note)
            })
    }
    #[cfg(not(feature = "documents"))]
    {
        let _ = path;
        false
    }
}

/// True when the file at `path` is read without a model, so `--offline` needs no
/// schema: tables (CSV, TSV, spreadsheets, JSON arrays, JSONL, YAML, Parquet, Avro, Arrow
/// and Feather, nested columns included; their schema
/// is induced from the columns), text tables in `.txt`, `.md`, `.rst`, `.org` or files
/// without an extension (MySQL, psql, ASCII box, fixed-width, reST, Org, GFM without outer
/// pipes; told by content, see [`crate::pipeline::grounded_v2::structured::text_tables`]),
/// nested JSON, YAML, TOML and XML documents (read as a
/// tree), source code, notebooks, chat exports, subtitles and meeting transcripts
/// (SRT, WebVTT, SBV), logs known by their lines (Apache/nginx access logs, syslog
/// RFC 3164/5424, logfmt; a `.log` of prose still needs a schema), Obsidian notes
/// (Markdown with frontmatter or `[[wikilinks]]`), RDF data (Turtle, N-Triples, N-Quads, TriG, JSON-LD, RDF/XML),
/// calendars, contacts, GeoJSON, GPX, ZIP archives (whose prose files are skipped offline),
/// e-mail (`.eml`, `.msg`, mbox: people, messages and replies from the headers, each
/// attachment read like a ZIP entry, the body skipped offline),
/// pictures, audio and video (what their embedded EXIF, ID3, Vorbis, MP4 or MOV tags say;
/// one with no tags gives an empty result and a warning)
/// and any of these compressed on its own (`.gz`, `.zst`, `.bz2`, `.xz`).
pub fn reads_without_model(path: &Path) -> bool {
    #[cfg(feature = "documents")]
    {
        // A folder qualifies when one of its files does; the others fail one by one.
        if path.is_dir() {
            let ok = walk_inputs(path)
                .map(|files| {
                    files
                        .iter()
                        .any(|(p, _)| p.is_file() && reads_without_model(p))
                })
                .unwrap_or(false);
            debug!(path = %path.display(), ok, "offline folder check");
            return ok;
        }
        if !path.is_file() {
            return false;
        }
        let Ok(data) = std::fs::read(path) else {
            return false;
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let ok = bytes_read_without_model(&data, content_type_for(path), name.as_deref(), 0);
        debug!(path = %path.display(), ok, "offline input check");
        ok
    }
    #[cfg(not(feature = "documents"))]
    {
        let _ = path;
        false
    }
}

/// The files of the Shapefile layer `path` names, read as one input: its `.shp` with
/// the `.shx`, `.dbf`, `.prj`, `.cpg`, `.dbt` and `.fpt` of the same name beside it; or a
/// `.dbf` with its `.cpg` or memo file. `None` for any other file, and for a `.dbf`
/// with no sidecar (it is read on its own). Names are file names (`cities.shp`).
pub fn layer_files(path: &Path) -> Option<Vec<(String, bytes::Bytes)>> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let wanted: &[&str] = match ext.as_str() {
        "shp" => crate::preprocess::datafile::LAYER_SIDECARS,
        "dbf" => &["cpg", "dbt", "fpt"],
        _ => return None,
    };
    let stem = path.file_stem()?.to_str()?;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut out = vec![(
        path.file_name()?.to_string_lossy().into_owned(),
        bytes::Bytes::from(std::fs::read(path).ok()?),
    )];
    let mut entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let (Some(s), Some(x)) = (
            p.file_stem().and_then(|s| s.to_str()),
            p.extension().and_then(|x| x.to_str()),
        ) else {
            continue;
        };
        if s == stem && wanted.contains(&x.to_ascii_lowercase().as_str()) && p.is_file() {
            if let Ok(d) = std::fs::read(&p) {
                out.push((
                    e.file_name().to_string_lossy().into_owned(),
                    bytes::Bytes::from(d),
                ));
            }
        }
    }
    if ext == "dbf" && out.len() == 1 {
        return None;
    }
    info!(path = %path.display(), files = out.len(), "layer files read together");
    Some(out)
}

/// Takes every Shapefile layer (a `.shp` and its sidecars) and every `.dbf` with a
/// sidecar out of a folder's `files`, each as the main file's relative path and the
/// layer's files (relative paths and bytes), so each layer is read as one input.
pub fn take_layer_bundles(
    root: &Path,
    files: &mut Vec<(PathBuf, Option<&'static str>)>,
) -> Vec<(String, Vec<(String, bytes::Bytes)>)> {
    let rel_of = |p: &Path| {
        p.strip_prefix(root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/")
    };
    let key = |p: &Path| -> Option<(PathBuf, String, String)> {
        Some((
            p.parent()?.to_path_buf(),
            p.file_stem()?.to_str()?.to_string(),
            p.extension()?.to_str()?.to_ascii_lowercase(),
        ))
    };
    let mains: Vec<PathBuf> = files
        .iter()
        .map(|(p, _)| p)
        .filter(|p| {
            key(p).is_some_and(|(dir, stem, ext)| {
                ext == "shp"
                    || (ext == "dbf"
                        && !files.iter().any(|(q, _)| {
                            key(q).is_some_and(|(d, s, x)| d == dir && s == stem && x == "shp")
                        })
                        && files.iter().any(|(q, _)| {
                            key(q).is_some_and(|(d, s, x)| {
                                d == dir && s == stem && matches!(x.as_str(), "cpg" | "dbt" | "fpt")
                            })
                        }))
            })
        })
        .cloned()
        .collect();
    let mut out = Vec::new();
    let mut taken: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for main in mains {
        let Some((dir, stem, ext)) = key(&main) else {
            continue;
        };
        let wanted: &[&str] = if ext == "shp" {
            crate::preprocess::datafile::LAYER_SIDECARS
        } else {
            &["cpg", "dbt", "fpt"]
        };
        let mut layer = Vec::new();
        for (p, _) in files.iter() {
            let Some((d, s, x)) = key(p) else { continue };
            if d == dir && s == stem && (*p == main || wanted.contains(&x.as_str())) {
                // A file that cannot be read is left to the per-file loop, which reports it.
                if let Ok(data) = std::fs::read(p) {
                    layer.push((rel_of(p), bytes::Bytes::from(data)));
                    taken.insert(p.clone());
                }
            }
        }
        // The main file first: it names the layer.
        layer.sort_by_key(|(n, _)| *n != rel_of(&main));
        info!(layer = %rel_of(&main), files = layer.len(), "layer files of the folder read together");
        out.push((rel_of(&main), layer));
    }
    files.retain(|(p, _)| !taken.contains(p));
    out
}

/// True when `path` is a file with nothing but whitespace in it (at most 4 KiB is read).
pub fn is_blank_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let blank = meta.is_file()
        && (meta.len() == 0
            || meta.len() <= 4096
                && std::fs::read(path).is_ok_and(|d| {
                    d.strip_prefix(b"\xef\xbb\xbf")
                        .unwrap_or(&d)
                        .iter()
                        .all(u8::is_ascii_whitespace)
                }));
    if blank {
        info!(path = %path.display(), "input file is empty");
    }
    blank
}

/// [`reads_without_model`] for bytes. A compressed file (`t.csv.gz`, `a.jsonl.zst`)
/// qualifies when the file inside it does; `depth` stops compression nested in itself.
#[cfg(feature = "documents")]
fn bytes_read_without_model(
    data: &[u8],
    ct: Option<&str>,
    name: Option<&str>,
    depth: usize,
) -> bool {
    // A file declared as RDF (`.ttl`, `.nt`, `.jsonld`...) is read without a model; when it
    // is broken, its reader says why rather than asking for a schema.
    if crate::preprocess::rdf::declared(ct).is_some() {
        return true;
    }
    // A ZIP package or archive cut short is read by the engine, which keeps what is
    // complete or says the cut left nothing, rather than asking for a schema.
    if oa_convert::archive::cut_short(data).is_some() {
        debug!("offline input check: zip cut short; the engine says what is left");
        return true;
    }
    // dBase, Shapefile, SPSS and Stata are read without a model; a damaged one gets
    // its reader's error (where it breaks), not a request for a schema.
    if ct.is_some_and(crate::preprocess::datafile::is_datafile_mime) {
        debug!("offline input check: declared statistics or GIS file");
        return true;
    }
    let Ok((modality, mime)) = crate::preprocess::detect_modality(data, ct) else {
        return false;
    };
    if crate::preprocess::datafile::is_datafile_mime(&mime) {
        debug!(mime, "offline input check: statistics or GIS file");
        return true;
    }
    if modality != crate::ir::Modality::Text {
        return true;
    }
    // Parquet, Avro and Arrow are read without a model; a damaged one gets its reader's
    // error (where it breaks), not a request for a schema.
    if crate::preprocess::columnar::is_columnar_mime(&mime) {
        debug!(mime, "offline input check: columnar data");
        return true;
    }
    if crate::preprocess::structured::compressed_codec(&mime).is_some() {
        let limits = oa_convert::archive::ZipLimits::default();
        if depth >= limits.max_depth {
            return false;
        }
        let mut budget = oa_convert::archive::Budget::new(&limits);
        // A stream that does not decompress, or is cut short before a complete record,
        // is read by the engine, which says why (`t.csv.gz: gzip stream is truncated at
        // byte 20; nothing complete to read`) instead of asking for a schema.
        let mut inner = match oa_convert::compressed::decompress(data, &limits, &mut budget) {
            Ok(inner) => inner,
            Err(e) => {
                debug!(error = %e, "offline input check: compressed stream unreadable; the engine says why");
                return true;
            }
        };
        if inner.truncated {
            let inner_name = name.and_then(oa_convert::compressed::inner_name);
            inner.data = crate::preprocess::structured::complete_records(
                std::mem::take(&mut inner.data),
                inner_name.or(inner.stored_name.as_deref()),
            );
            if inner.data.iter().all(u8::is_ascii_whitespace) {
                debug!("offline input check: compressed stream cut short before a complete record; the engine says why");
                return true;
            }
        }
        let inner_name = name
            .and_then(oa_convert::compressed::inner_name)
            .map(str::to_string)
            .or(inner.stored_name);
        let inner_ct = inner_name
            .as_deref()
            .and_then(|n| content_type_for(Path::new(n)));
        return bytes_read_without_model(&inner.data, inner_ct, inner_name.as_deref(), depth + 1);
    }
    // A file declared as JSON or JSON Lines that reads nowhere gets its format error from
    // the engine (line and column), not a request for a schema.
    if std::str::from_utf8(data)
        .ok()
        .and_then(|t| crate::schema::tree_induce::json_error(t, &mime))
        .is_some()
    {
        debug!("offline input check: declared JSON that does not read; the engine says why");
        return true;
    }
    // An Obsidian note: notes, links and sections are read without a model.
    if crate::preprocess::obsidian::is_markdown(&mime, name)
        && std::str::from_utf8(data).is_ok_and(crate::preprocess::obsidian::looks_like_note)
    {
        debug!("offline input check: obsidian note");
        return true;
    }
    if let Some(syntax) = crate::preprocess::rdf::sniff_bytes(data, ct, &mime) {
        debug!(syntax = syntax.name(), "offline input check: rdf data");
        return true;
    }
    if let Some(format) = crate::preprocess::graph::sniff_bytes(data, ct, &mime) {
        debug!(format = format.name(), "offline input check: graph file");
        return true;
    }
    crate::preprocess::structured::is_archive_mime(&mime)
        || matches!(
            oa_convert::Format::from_mime(&mime),
            Some(oa_convert::Format::Eml | oa_convert::Format::Msg)
        )
        || mime == crate::preprocess::structured::SQLITE_MIME
        || oa_convert::Kind::from_mime(&mime).is_some()
        || is_table_input(data, ct, name)
}

/// Types a file of flat tables may have (CSV, TSV, spreadsheets, JSON arrays, JSON
/// Lines, YAML lists, Parquet, Avro, Arrow), compressed or not: the ones worth reading to
/// find out.
#[cfg(feature = "documents")]
const TABLE_MIMES: &[&str] = &[
    "text/csv",
    "text/tab-separated-values",
    "application/json",
    "application/x-ndjson",
    "application/yaml",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    "application/vnd.oasis.opendocument.spreadsheet",
    "application/vnd.ms-excel",
    "application/vnd.apache.parquet",
    "application/vnd.apache.avro",
    "application/vnd.apache.arrow.file",
    "application/vnd.apache.arrow.stream",
    "application/x-dbf",
    "application/x-spss-sav",
    "application/x-stata-dta",
];

/// True when the file's name says it may hold flat tables (see [`table_file`]); cheap,
/// nothing is read.
#[cfg(feature = "documents")]
pub fn may_be_table_file(path: &Path) -> bool {
    inner_content_type(path)
        .or_else(|| content_type_for(path))
        .is_some_and(|m| TABLE_MIMES.contains(&m))
}

/// True when the file holds flat tables and nothing else (pictures aside): no prose, no
/// nested document, no facts read some other way. Such files of a folder are read
/// together, so their foreign keys link across files.
#[cfg(feature = "documents")]
pub fn table_file(data: &[u8], ct: Option<&str>, name: Option<&str>) -> bool {
    use crate::schema::table_induce::{is_table_part, table_only};
    let cfg = crate::config::PreprocessingConfig::default();
    crate::preprocess::preprocess_parts_named(data, ct, name, &cfg).is_ok_and(|parts| {
        table_only(&parts)
            && parts
                .iter()
                .all(|p| p.input.modality == crate::ir::Modality::Image || is_table_part(p))
    })
}

/// True when every part of `data` is a table or a nested document (plus prebuilt facts or
/// images), so the engine reads it without a model on its own (`table_only`).
#[cfg(feature = "documents")]
pub fn deterministic_structured_file(data: &[u8], ct: Option<&str>, name: Option<&str>) -> bool {
    let cfg = crate::config::PreprocessingConfig::default();
    crate::preprocess::preprocess_parts_named(data, ct, name, &cfg)
        .is_ok_and(|parts| crate::schema::table_induce::table_only(&parts))
}

/// True when the file holds only tables or nested documents, whose schema is induced
/// without a model, or a document whose tables are carved out of its prose
/// ([`crate::schema::doc_tables`]), as the engine reads it offline.
#[cfg(feature = "documents")]
fn is_table_input(data: &[u8], ct: Option<&str>, name: Option<&str>) -> bool {
    let cfg = crate::config::PreprocessingConfig::default();
    crate::preprocess::preprocess_parts_named(data, ct, name, &cfg)
        .map(|mut parts| {
            crate::schema::doc_tables::reads_offline_without_schema(
                &mut parts,
                name.unwrap_or_default(),
            )
        })
        .unwrap_or(false)
}

/// True for `http://` and `https://` inputs.
pub fn is_url(s: &str) -> bool {
    let l = s.get(..8).unwrap_or(s).to_ascii_lowercase();
    l.starts_with("http://") || l.starts_with("https://")
}

/// A downloaded input: its bytes, the MIME type the server sent (generic binary types
/// dropped), and a file name taken from the URL path.
pub struct Download {
    pub bytes: Vec<u8>,
    pub content_type: Option<String>,
    pub filename: String,
}

/// Downloads `url`, refusing bodies over `max_bytes` (checked against Content-Length
/// first, then while streaming).
pub async fn download(url: &str, max_bytes: usize) -> Result<Download> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .user_agent(concat!("ontology-anything/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| EngineError::Internal(format!("cannot build HTTP client: {e}")))?;
    info!(url, "download started");
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| EngineError::BadRequest(format!("cannot download {url}: {e}")))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(EngineError::BadRequest(format!(
            "cannot download {url}: HTTP {status}"
        )));
    }
    if let Some(len) = resp.content_length() {
        if len as usize > max_bytes {
            return Err(EngineError::PayloadTooLarge(format!(
                "{url} is {len} bytes; the limit is {max_bytes}"
            )));
        }
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|v| {
            !v.is_empty()
                && !matches!(
                    v.as_str(),
                    "application/octet-stream" | "binary/octet-stream" | "application/x-download"
                )
        });
    let path = resp.url().path().to_string();
    let filename = path
        .rsplit('/')
        .find(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| resp.url().host_str().map(str::to_string))
        .unwrap_or_else(|| "download".to_string());
    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| EngineError::BadRequest(format!("cannot download {url}: {e}")))?
    {
        if bytes.len() + chunk.len() > max_bytes {
            return Err(EngineError::PayloadTooLarge(format!(
                "{url} is larger than the {max_bytes}-byte limit"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    // The server's type wins; a known file extension fills in when it sent none.
    let content_type =
        content_type.or_else(|| content_type_for(Path::new(&filename)).map(str::to_string));
    info!(url, bytes = bytes.len(), content_type = content_type.as_deref().unwrap_or("auto"), file = %filename, "download finished");
    Ok(Download {
        bytes,
        content_type,
        filename,
    })
}

/// Reads a schema file in any format [`crate::schema::load`] reads: this engine's schema
/// (JSON or YAML), an auto-ontology-mcp export, Turtle, N-Triples, RDF/XML, JSON-LD,
/// OWL/XML, OWL Functional Syntax, Manchester OWL Syntax, SQL DDL, JSON Schema or plain
/// English sentences ([`crate::schema::prose`]), told
/// apart by content. Unknown keys fail with the closest known key named, and subtypes
/// inherit their parent's properties.
pub fn load_schema(path: &Path) -> Result<OntologySchema> {
    load_schema_with_warnings(path).map(|(s, _)| s)
}

/// [`load_schema`] plus what the file says that the schema cannot hold (OWL rules such
/// as `owl:inverseOf`, SQL triggers, JSON Schema `oneOf`), one plain-English line per
/// kind with its count, for `meta.warnings`.
pub fn load_schema_with_warnings(path: &Path) -> Result<(OntologySchema, Vec<String>)> {
    load_schema_with_lineage(path).map(|(s, w, _)| (s, w))
}

/// [`load_schema_with_warnings`] plus what the file says it was made from
/// ([`crate::schema::load::schema_lineage`]) and what its export left out
/// ([`crate::schema::load::schema_not_exported`]), for `meta.schema_derived_from` and
/// `meta.schema_not_exported`, the rules that cannot all be kept
/// ([`crate::schema::contradictions::find`]), for `meta.schema_contradictions`, and a
/// property `same_as` that adds a rule or leaves no possible pair
/// ([`crate::schema::property_rules::find`]), for `meta.property_rule_added`.
pub fn load_schema_with_lineage(
    path: &Path,
) -> Result<(OntologySchema, Vec<String>, crate::schema::SchemaOrigin)> {
    // `ohi:w3c/prov-o@2013`: fetch the ontology from ohi.dev (or take it from the cache)
    // and read the file like any other schema file.
    let name = path.to_string_lossy();
    if crate::ohi::is_ohi_ref(&name) {
        let fetched = crate::ohi::fetch(&name)?;
        let (schema, mut warnings, origin) = load_schema_file(&fetched.path)?;
        warnings.extend(fetched.warnings);
        return Ok((schema, warnings, origin));
    }
    load_schema_file(path)
}

/// [`load_schema_with_lineage`] for a file on disk, even one whose path starts with `ohi:`
/// (the cache directory can).
fn load_schema_file(
    path: &Path,
) -> Result<(OntologySchema, Vec<String>, crate::schema::SchemaOrigin)> {
    let raw = std::fs::read_to_string(path).map_err(|e| {
        EngineError::BadRequest(format!("cannot read schema {}: {e}", path.display()))
    })?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let (mut schema, mut warnings, format, mut lineage) =
        crate::schema::load::schema_from_text_with_lineage(&raw, &ext)
            .map_err(|e| EngineError::InvalidSchema(format!("{}: {e}", path.display())))?;
    // Before subtypes copy inherited rules: a rule is named where it is written.
    let found = crate::schema::contradictions::find(&schema);
    let rules = crate::schema::property_rules::find(&schema);
    schema.expand_inheritance();
    schema.validate()?;
    warnings.extend(schema.relation_rule_warnings());
    warnings.extend(found.warnings);
    warnings.extend(rules.warnings);
    lineage.contradictions = found.items;
    lineage.property_rule_added = rules.items;
    warnings.extend(schema.unit_warnings());
    info!(
        path = %path.display(),
        format = format.as_str(),
        entity_types = schema.entity_types.len(),
        relation_types = schema.relation_types.len(),
        warnings = warnings.len(),
        "schema loaded"
    );
    Ok((schema, warnings, lineage))
}

/// Loads a `--known-entities` file (JSON or YAML; see [`crate::schema::KnownEntity`]).
pub fn load_known_entities(path: &Path) -> Result<Vec<crate::schema::KnownEntity>> {
    let raw = std::fs::read_to_string(path).map_err(|e| {
        EngineError::BadRequest(format!(
            "cannot read known entities {}: {e}",
            path.display()
        ))
    })?;
    let list = crate::schema::parse_known_entities(&raw)
        .map_err(|e| EngineError::BadRequest(format!("{}: {e}", path.display())))?;
    info!(path = %path.display(), known = list.len(), "known entities loaded");
    Ok(list)
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    /// `false` when a failure only disables part of the engine.
    pub required: bool,
    pub detail: String,
}

/// Checks what the engine needs at run time: config, API key and `ffmpeg`.
pub fn doctor() -> Vec<Check> {
    let mut checks = Vec::with_capacity(4);

    let config = EngineConfig::from_env_or_file();
    let config_detail = match (&config, std::env::var("ONTOLOGY_CONFIG")) {
        (Ok(_), Ok(p)) => format!("loaded {p}"),
        (Ok(_), Err(_)) => "built-in defaults (set ONTOLOGY_CONFIG to use a file)".to_string(),
        (Err(e), _) => e.to_string(),
    };
    checks.push(Check {
        name: "config",
        ok: config.is_ok(),
        required: true,
        detail: config_detail,
    });

    let key_env = config
        .as_ref()
        .map(|c| c.provider.openrouter.api_key_env.clone())
        .unwrap_or_else(|_| "OPENROUTER_API_KEY".to_string());
    let has_key = std::env::var(&key_env)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    checks.push(Check {
        name: "api_key",
        ok: has_key,
        required: false,
        detail: if has_key {
            format!("{key_env} is set")
        } else if config.as_ref().is_ok_and(|c| !c.providers.is_empty()) {
            format!("{key_env} is not set; OpenRouter is off, the [[providers]] below still work")
        } else {
            format!(
                "{key_env} is not set; use a local model server (`extract --base-url http://localhost:11434/v1 --model llama3.1`) or `extract --offline` (tables)"
            )
        },
    });

    let ffmpeg = Command::new("ffmpeg").arg("-version").output();
    let (ff_ok, ff_detail) = match ffmpeg {
        Ok(out) if out.status.success() => {
            let first = String::from_utf8_lossy(&out.stdout);
            let line = first.lines().next().unwrap_or("ffmpeg").to_string();
            (true, line)
        }
        _ => (
            false,
            "ffmpeg not found on PATH; video input is disabled".to_string(),
        ),
    };
    checks.push(Check {
        name: "ffmpeg",
        ok: ff_ok,
        required: false,
        detail: ff_detail,
    });

    let home = home_dir();
    let cwd = std::env::current_dir().ok();
    let installed = installed_skill_paths(home.as_deref(), cwd.as_deref());
    let skill_ok = !installed.is_empty();
    checks.push(Check {
        name: "agent_skill",
        ok: skill_ok,
        required: false,
        detail: if skill_ok {
            let paths: Vec<String> = installed.iter().map(|p| p.display().to_string()).collect();
            format!("installed at {}", paths.join(", "))
        } else {
            "not installed; run `ontology-anything skill install` (or `--agent <name>`)".to_string()
        },
    });

    for c in &checks {
        info!(check = c.name, ok = c.ok, required = c.required, detail = %c.detail, "doctor check");
    }
    checks
}

/// One check a `[[providers]]` entry: `GET {base_url}/models` answers and lists its
/// `text_model`. Required only for the default provider.
pub async fn provider_checks(config: &EngineConfig) -> Vec<Check> {
    let mut checks = Vec::with_capacity(config.providers.len());
    for p in &config.providers {
        let key = p.resolve_api_key();
        let listed = crate::provider::openai_compatible::list_models(
            &p.base_url,
            key.as_deref(),
            std::time::Duration::from_secs(5),
        )
        .await;
        let (ok, detail) = match listed {
            Ok(models) if models.iter().any(|m| m == &p.text_model) => (
                true,
                format!(
                    "{} at {}: reachable, serves {}",
                    p.name, p.base_url, p.text_model
                ),
            ),
            Ok(models) => (
                false,
                format!(
                    "{} at {}: reachable, but {} is not among its {} model(s): {}",
                    p.name,
                    p.base_url,
                    p.text_model,
                    models.len(),
                    models
                        .iter()
                        .take(8)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
            Err(e) => (false, format!("{} at {}: {e}", p.name, p.base_url)),
        };
        let check = Check {
            name: "provider",
            ok,
            required: p.name == config.provider.default_provider,
            detail,
        };
        info!(check = check.name, ok = check.ok, detail = %check.detail, "doctor check");
        checks.push(check);
    }
    checks
}

/// Coding agents whose skill folders `skill install` and `doctor` know about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkillAgent {
    /// Cross-agent Agent Skills standard (`~/.agents/skills`, `.agents/skills`).
    Agents,
    Claude,
    Codex,
    /// Google Antigravity (`~/.gemini/config/skills`, `.agents/skills`).
    Antigravity,
    /// xAI Grok (`~/.grok/skills`, `.grok/skills`).
    Grok,
    /// Meta Muse (`~/.muse/skills`, `.muse/skills`).
    Muse,
    Cursor,
    Gemini,
    Opencode,
    Copilot,
    Windsurf,
}

impl SkillAgent {
    pub const ALL: &'static [SkillAgent] = &[
        SkillAgent::Agents,
        SkillAgent::Claude,
        SkillAgent::Codex,
        SkillAgent::Antigravity,
        SkillAgent::Grok,
        SkillAgent::Muse,
        SkillAgent::Cursor,
        SkillAgent::Gemini,
        SkillAgent::Opencode,
        SkillAgent::Copilot,
        SkillAgent::Windsurf,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SkillAgent::Agents => "agents",
            SkillAgent::Claude => "claude",
            SkillAgent::Codex => "codex",
            SkillAgent::Antigravity => "antigravity",
            SkillAgent::Grok => "grok",
            SkillAgent::Muse => "muse",
            SkillAgent::Cursor => "cursor",
            SkillAgent::Gemini => "gemini",
            SkillAgent::Opencode => "opencode",
            SkillAgent::Copilot => "copilot",
            SkillAgent::Windsurf => "windsurf",
        }
    }

    /// Personal skills folder under `home`.
    pub fn personal_dir(self, home: &Path) -> PathBuf {
        match self {
            SkillAgent::Agents => home.join(".agents").join("skills"),
            SkillAgent::Claude => home.join(".claude").join("skills"),
            SkillAgent::Codex => home.join(".codex").join("skills"),
            SkillAgent::Antigravity => home.join(".gemini").join("config").join("skills"),
            SkillAgent::Grok => home.join(".grok").join("skills"),
            SkillAgent::Muse => home.join(".muse").join("skills"),
            SkillAgent::Cursor => home.join(".cursor").join("skills"),
            SkillAgent::Gemini => home.join(".gemini").join("skills"),
            SkillAgent::Opencode => home.join(".config").join("opencode").join("skills"),
            SkillAgent::Copilot => home.join(".copilot").join("skills"),
            SkillAgent::Windsurf => home.join(".codeium").join("windsurf").join("skills"),
        }
    }

    /// Project-scoped skills folder under a repository root.
    pub fn project_dir(self, root: &Path) -> PathBuf {
        match self {
            SkillAgent::Agents => root.join(".agents").join("skills"),
            SkillAgent::Claude => root.join(".claude").join("skills"),
            SkillAgent::Codex => root.join(".codex").join("skills"),
            SkillAgent::Antigravity => root.join(".agents").join("skills"),
            SkillAgent::Grok => root.join(".grok").join("skills"),
            SkillAgent::Muse => root.join(".muse").join("skills"),
            SkillAgent::Cursor => root.join(".cursor").join("skills"),
            SkillAgent::Gemini => root.join(".gemini").join("skills"),
            SkillAgent::Opencode => root.join(".opencode").join("skills"),
            SkillAgent::Copilot => root.join(".github").join("skills"),
            SkillAgent::Windsurf => root.join(".windsurf").join("skills"),
        }
    }

    fn config_root(self, home: &Path) -> PathBuf {
        match self {
            SkillAgent::Agents => home.join(".agents"),
            SkillAgent::Claude => home.join(".claude"),
            SkillAgent::Codex => home.join(".codex"),
            SkillAgent::Antigravity => home.join(".gemini").join("antigravity-cli"),
            SkillAgent::Grok => home.join(".grok"),
            SkillAgent::Muse => home.join(".muse"),
            SkillAgent::Cursor => home.join(".cursor"),
            SkillAgent::Gemini => home.join(".gemini"),
            SkillAgent::Opencode => home.join(".config").join("opencode"),
            SkillAgent::Copilot => home.join(".copilot"),
            SkillAgent::Windsurf => home.join(".codeium").join("windsurf"),
        }
    }
}

/// Returns the user's home directory from `HOME` or `USERPROFILE`.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// `~/.agents/skills`, the cross-agent Agent Skills folder.
pub fn default_skill_dir() -> Option<PathBuf> {
    Some(SkillAgent::Agents.personal_dir(&home_dir()?))
}

/// Returns `~/.agents/skills` plus the personal skills folder of every agent whose
/// config folder already exists under `home`.
pub fn auto_skill_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![SkillAgent::Agents.personal_dir(home)];
    for &agent in SkillAgent::ALL {
        if agent == SkillAgent::Agents {
            continue;
        }
        if agent.config_root(home).is_dir() {
            dirs.push(agent.personal_dir(home));
        }
    }
    dirs
}

/// Every known personal or project `SKILL.md` path that currently exists on disk.
pub fn installed_skill_paths(home: Option<&Path>, cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if let Some(home) = home {
        for &agent in SkillAgent::ALL {
            let path = agent.personal_dir(home).join(SKILL_NAME).join("SKILL.md");
            if path.exists() {
                found.push(path);
            }
        }
    }
    if let Some(cwd) = cwd {
        for &agent in SkillAgent::ALL {
            let path = agent.project_dir(cwd).join(SKILL_NAME).join("SKILL.md");
            if path.exists() && !found.contains(&path) {
                found.push(path);
            }
        }
    }
    found
}

/// Writes `<dir>/ontology-anything/SKILL.md` and returns its path.
pub fn install_skill(dir: &Path) -> Result<PathBuf> {
    let target = dir.join(SKILL_NAME);
    std::fs::create_dir_all(&target)
        .map_err(|e| EngineError::Internal(format!("cannot create {}: {e}", target.display())))?;
    let path = target.join("SKILL.md");
    std::fs::write(&path, SKILL_MD)
        .map_err(|e| EngineError::Internal(format!("cannot write {}: {e}", path.display())))?;
    info!(path = %path.display(), "agent skill installed");
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guesses_tabular_types() {
        assert_eq!(content_type_for(Path::new("a.CSV")), Some("text/csv"));
        assert_eq!(
            content_type_for(Path::new("a.yml")),
            Some("application/yaml")
        );
        assert_eq!(content_type_for(Path::new("a")), None);
    }

    #[test]
    fn guesses_document_and_new_image_types() {
        assert_eq!(
            content_type_for(Path::new("r.PDF")),
            Some("application/pdf")
        );
        assert_eq!(
            content_type_for(Path::new("a.xlsx")),
            Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")
        );
        assert_eq!(content_type_for(Path::new("m.eml")), Some("message/rfc822"));
        assert_eq!(content_type_for(Path::new("s.tif")), Some("image/tiff"));
        assert!(is_url("HTTPS://example.com/a.pdf"));
        assert!(!is_url("docs/a.pdf"));
    }

    #[test]
    fn skill_has_front_matter() {
        assert!(SKILL_MD.starts_with("---\nname: ontology-anything\n"));
    }
}
