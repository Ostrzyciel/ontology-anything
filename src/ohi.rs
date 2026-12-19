//! `--schema ohi:<namespace>/<name>[@version][#format]`: an ontology from the
//! [ohi.dev](https://ohi.dev) catalog as the schema, fetched with the `ohi-sdk` crate.
//!
//! The engine looks up the reference in the catalog (`ohi:w3c/prov-o` is the latest
//! release, `ohi:w3c/prov-o@2013` the latest revision of 2013) and downloads one file of
//! the release: the format named after `#` (`ohi:w3c/prov-o@2013#linkml-yaml`), else the
//! publisher's own file in the first format of [`READ_ORDER`], else the first file ohi.dev
//! generated in that order. It checks the file's SHA-256 against the one the release lists
//! and keeps the file under [`cache_dir`] by that hash, so the next run downloads nothing.
//! It still asks for the release's metadata on every run, since `@2013` can gain a revision.
//!
//! It does not fetch the ontologies the release builds on, and names each one in a warning,
//! as it does for any other part of a schema it did not read.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ::ohi::{
    Artifact, ArtifactOrigin, CatalogClient, CatalogConfig, Format, HttpClient, HttpError,
    HttpResponse, Publication,
};
use sha2::{Digest, Sha256};
use tracing::info;

use crate::error::{EngineError, Result};

/// What a `--schema` value starts with to name an ohi.dev ontology.
pub const PREFIX: &str = "ohi:";

/// The formats `--schema` reads, in the order the engine picks one when the reference
/// names none: OWL first (the most complete reader), then RDFS, SHACL, LinkML and Neo4j
/// OGS. `--schema` does not read Apache Ossie or OKF bundles.
pub const READ_ORDER: [Format; 6] = [
    Format::OwlTurtle,
    Format::OwlRdfxml,
    Format::RdfsTurtle,
    Format::ShaclTurtle,
    Format::LinkmlYaml,
    Format::Neo4jYaml,
];

/// True when `s` names an ohi.dev ontology (`ohi:w3c/prov-o`).
pub fn is_ohi_ref(s: &str) -> bool {
    s.get(..PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
}

/// A parsed `ohi:` reference: what the catalog is asked for, and the format, if named.
#[derive(Debug, Clone, PartialEq)]
pub struct OhiRef {
    /// `namespace/name[@version]`, or a release URL.
    pub target: String,
    pub format: Option<Format>,
}

/// Reads `ohi:<target>[#format]`.
pub fn parse(s: &str) -> Result<OhiRef> {
    let rest = s
        .get(PREFIX.len()..)
        .filter(|_| is_ohi_ref(s))
        .ok_or_else(|| EngineError::BadRequest(format!("not an ohi.dev reference: {s}")))?;
    let (target, format) = match rest.rsplit_once('#') {
        Some((t, f)) => (t, Some(format_named(f)?)),
        None => (rest, None),
    };
    if target.is_empty() {
        return Err(EngineError::BadRequest(format!(
            "{s} names no ontology: write ohi:<namespace>/<name>[@version], such as ohi:w3c/prov-o@2013"
        )));
    }
    Ok(OhiRef {
        target: target.to_string(),
        format,
    })
}

fn format_named(name: &str) -> Result<Format> {
    let all = READ_ORDER.map(|f| f.to_string());
    READ_ORDER
        .into_iter()
        .find(|f| f.to_string() == name)
        .ok_or_else(|| {
            EngineError::BadRequest(format!(
                "unknown ohi.dev format '{name}': --schema reads {}",
                all.join(", ")
            ))
        })
}

/// The file of a release to read: `want` when given (the publisher's own file first),
/// else the publisher's own file in [`READ_ORDER`], else a generated one in that order.
pub fn pick(artifacts: &[Artifact], want: Option<Format>) -> Result<&Artifact> {
    let upstream = |a: &&Artifact| a.origin == ArtifactOrigin::Upstream;
    let of = |f: Format| artifacts.iter().filter(move |a| a.format == f);
    let found = match want {
        Some(f) => of(f).find(upstream).or_else(|| of(f).next()),
        None => READ_ORDER
            .into_iter()
            .find_map(|f| of(f).find(upstream))
            .or_else(|| READ_ORDER.into_iter().find_map(|f| of(f).next())),
    };
    found.ok_or_else(|| {
        let have: Vec<String> = artifacts.iter().map(|a| a.format.to_string()).collect();
        let wanted = match want {
            Some(f) => format!("no {f} file"),
            None => "no file --schema reads".to_string(),
        };
        EngineError::BadRequest(format!(
            "the ohi.dev release has {wanted} (it has: {})",
            if have.is_empty() {
                "none".to_string()
            } else {
                have.join(", ")
            }
        ))
    })
}

/// A fetched schema file and what was left out of it.
#[derive(Debug)]
pub struct Fetched {
    /// The verified file in the cache.
    pub path: PathBuf,
    /// One line per ontology the release builds on, none of them fetched.
    pub warnings: Vec<String>,
}

/// Where fetched files are kept: `ONTOLOGY_OHI_CACHE`, else `ontology-anything/ohi` in
/// `XDG_CACHE_HOME` or `~/.cache`, else in the temp directory.
pub fn cache_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("ONTOLOGY_OHI_CACHE") {
        return PathBuf::from(d);
    }
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("ontology-anything").join("ohi")
}

/// Fetches `ohi:<target>[#format]` from ohi.dev into [`cache_dir`].
pub fn fetch(reference: &str) -> Result<Fetched> {
    let client = CatalogClient::with_http(&CatalogConfig::default(), ReqwestBridge)
        .map_err(|e| EngineError::Internal(format!("cannot set up the ohi.dev client: {e}")))?;
    fetch_with(&client, &cache_dir(), reference)
}

/// [`fetch`] with a given client and cache directory.
pub fn fetch_with(client: &CatalogClient, cache: &Path, reference: &str) -> Result<Fetched> {
    let r = parse(reference)?;
    let failed = |e: ::ohi::CatalogException| EngineError::BadRequest(format!("{reference}: {e}"));
    let publication = client.inspect(&r.target).map_err(failed)?;
    let artifact = pick(&publication.artifacts, r.format)
        .map_err(|e| EngineError::BadRequest(format!("{reference}: {e}")))?;
    let path = cached_path(cache, artifact)?;
    if std::fs::read(&path).is_ok_and(|b| sha256_hex(&b).eq_ignore_ascii_case(&artifact.sha256)) {
        info!(reference, path = %path.display(), "ohi.dev schema already in the cache");
    } else {
        let bytes = client.get(&artifact.url).map_err(failed)?;
        let got = sha256_hex(&bytes);
        if !got.eq_ignore_ascii_case(&artifact.sha256) {
            return Err(EngineError::BadRequest(format!(
                "{reference}: {} has SHA-256 {got}, but the release lists {}",
                artifact.url, artifact.sha256
            )));
        }
        write_atomically(&path, &bytes)?;
    }
    info!(
        reference,
        release = %release_name(&publication),
        format = %artifact.format,
        origin = %artifact.origin,
        licenses = %publication.licenses.join(", "),
        path = %path.display(),
        "ohi.dev schema fetched"
    );
    Ok(Fetched {
        path,
        warnings: dependency_warnings(&publication),
    })
}

fn release_name(p: &Publication) -> String {
    format!("{}/{}@{}", p.namespace, p.name, p.version)
}

/// One line per ontology the release builds on, each named, none fetched.
fn dependency_warnings(p: &Publication) -> Vec<String> {
    if p.dependencies.is_empty() {
        return Vec::new();
    }
    let names: Vec<&str> = p.dependencies.iter().map(|d| d.base_url.as_str()).collect();
    vec![format!(
        "ohi.dev: {} builds on {} ontolog{} the engine did not fetch: {}",
        release_name(p),
        names.len(),
        if names.len() == 1 { "y" } else { "ies" },
        names.join(", ")
    )]
}

/// `<cache>/<sha256>/<file name from the URL>`, so the file keeps its extension.
fn cached_path(cache: &Path, a: &Artifact) -> Result<PathBuf> {
    let hex = a.sha256.to_ascii_lowercase();
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(EngineError::BadRequest(format!(
            "{}: the release lists no valid SHA-256 ({})",
            a.url, a.sha256
        )));
    }
    let name = a
        .url
        .split(['?', '#'])
        .next()
        .and_then(|u| u.rsplit('/').next())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .unwrap_or("schema");
    Ok(cache.join(hex).join(name))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let io =
        |e: std::io::Error| EngineError::Internal(format!("cannot write {}: {e}", path.display()));
    std::fs::create_dir_all(dir).map_err(io)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
    std::io::Write::write_all(&mut tmp, bytes).map_err(io)?;
    tmp.persist(path).map_err(|e| io(e.error))?;
    Ok(())
}

/// The SDK's blocking [`HttpClient`] on the engine's own `reqwest`, so the build has one
/// HTTP stack, not two. Each request runs on its own thread and runtime, which works
/// both inside the engine's tokio runtime and outside any.
struct ReqwestBridge;

impl HttpClient for ReqwestBridge {
    fn get(&self, url: &str, timeout: Duration) -> std::result::Result<HttpResponse, HttpError> {
        let transfer = |e: Box<dyn std::error::Error + Send + Sync>| HttpError::Transfer(e);
        std::thread::scope(|s| {
            s.spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| transfer(e.into()))?;
                rt.block_on(async {
                    let client = reqwest::Client::builder()
                        .timeout(timeout)
                        .redirect(reqwest::redirect::Policy::none())
                        .user_agent(concat!("ontology-anything/", env!("CARGO_PKG_VERSION")))
                        .build()
                        .map_err(|e| transfer(e.into()))?;
                    let resp = client
                        .get(url)
                        .header(reqwest::header::ACCEPT_ENCODING, "identity")
                        .send()
                        .await
                        .map_err(|e| {
                            if e.is_timeout() {
                                HttpError::Timeout(e.into())
                            } else {
                                transfer(e.into())
                            }
                        })?;
                    let status = resp.status().as_u16();
                    let content_encoding = resp
                        .headers()
                        .get(reqwest::header::CONTENT_ENCODING)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let body = resp
                        .bytes()
                        .await
                        .map(|b| b.to_vec())
                        .map_err(|e| transfer(e.into()));
                    Ok(HttpResponse {
                        status,
                        content_encoding,
                        body,
                    })
                })
            })
            .join()
            .unwrap_or_else(|_| Err(transfer("the ohi.dev request thread panicked".into())))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact(format: Format, origin: ArtifactOrigin) -> Artifact {
        Artifact::new(
            format,
            origin,
            Vec::new(),
            "0".repeat(64),
            1,
            format!("https://hub.test/files/x.{format}"),
        )
    }

    #[test]
    fn reads_references() {
        assert!(is_ohi_ref("OHI:w3c/prov-o"));
        assert!(!is_ohi_ref("schema.yaml"));
        assert_eq!(
            parse("ohi:w3c/prov-o@2013#linkml-yaml").unwrap(),
            OhiRef {
                target: "w3c/prov-o@2013".into(),
                format: Some(Format::LinkmlYaml)
            }
        );
        assert_eq!(parse("ohi:w3c/prov-o").unwrap().format, None);
        let e = parse("ohi:w3c/prov-o#ossie-yaml").unwrap_err().to_string();
        assert!(e.contains("unknown ohi.dev format 'ossie-yaml'"), "{e}");
        assert!(parse("ohi:").is_err());
    }

    #[test]
    fn picks_the_publishers_file_first() {
        let list = [
            artifact(Format::LinkmlYaml, ArtifactOrigin::Generated),
            artifact(Format::OwlTurtle, ArtifactOrigin::Generated),
            artifact(Format::ShaclTurtle, ArtifactOrigin::Upstream),
        ];
        // The publisher wrote SHACL; the OWL file is ohi.dev's conversion of it.
        assert_eq!(pick(&list, None).unwrap().format, Format::ShaclTurtle);
        assert_eq!(
            pick(&list, Some(Format::LinkmlYaml)).unwrap().format,
            Format::LinkmlYaml
        );
        let generated = [
            artifact(Format::Neo4jYaml, ArtifactOrigin::Generated),
            artifact(Format::LinkmlYaml, ArtifactOrigin::Generated),
        ];
        assert_eq!(pick(&generated, None).unwrap().format, Format::LinkmlYaml);
        let e = pick(&generated, Some(Format::OwlTurtle))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("no owl-turtle file (it has: neo4j-yaml, linkml-yaml)"),
            "{e}"
        );
        let unread = [artifact(Format::OssieYaml, ArtifactOrigin::Upstream)];
        assert!(pick(&unread, None).is_err());
    }

    #[test]
    fn keeps_the_file_name_under_its_hash() {
        let a = artifact(Format::OwlTurtle, ArtifactOrigin::Upstream);
        let p = cached_path(Path::new("/c"), &a).unwrap();
        assert_eq!(p, Path::new("/c").join("0".repeat(64)).join("x.owl-turtle"));
        let mut bad = a.clone();
        bad.sha256 = "../../etc".into();
        assert!(cached_path(Path::new("/c"), &bad).is_err());
    }
}
