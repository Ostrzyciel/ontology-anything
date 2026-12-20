//! `--schema ohi:<namespace>/<name>[@version][#format]` fetches the schema from the ohi.dev
//! catalog (`src/ohi.rs`). The tests run offline: a fake HTTP client serves one release
//! whose LinkML file is `tests/fixtures/linkml/team.linkml.yaml`. The engine must check the
//! file against the release's SHA-256, load it to the same schema as the local copy, read
//! it from the cache the second time, and name the release's dependency in a warning.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ohi::{CatalogClient, CatalogConfig, HttpClient, HttpError, HttpResponse};
use ontology_engine::cli::load_schema_with_warnings;
use ontology_engine::ohi::fetch_with;
use serde_json::json;
use sha2::{Digest, Sha256};

const RELEASE: &str = "https://hub.test/files/packages/acme/team/1.0/";
const FILE: &str = "https://hub.test/files/packages/acme/team/1.0/team.linkml.yaml";

/// Serves fixed bodies by URL (404 otherwise) and records every URL it was asked for.
#[derive(Clone, Default)]
struct Fake {
    bodies: Arc<BTreeMap<String, Vec<u8>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl HttpClient for Fake {
    fn get(&self, url: &str, _timeout: Duration) -> Result<HttpResponse, HttpError> {
        self.asked.lock().unwrap().push(url.to_string());
        let (status, body) = match self.bodies.get(url) {
            Some(b) => (200, b.clone()),
            None => (404, b"{}".to_vec()),
        };
        Ok(HttpResponse {
            status,
            content_encoding: None,
            body: Ok(body),
        })
    }
}

fn team_linkml() -> Vec<u8> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linkml/team.linkml.yaml");
    std::fs::read(p).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A release with the LinkML file (listed with `sha256` and `size_bytes`), an OKF bundle
/// `--schema` does not read, and one dependency.
fn release(sha256: &str, size_bytes: u64) -> Vec<u8> {
    json!({
        "schema_version": 2,
        "base_url": RELEASE,
        "version": "1.0",
        "namespace": "acme",
        "name": "team",
        "description": "Teams and their projects.",
        "keywords": [],
        "artifacts": [
            {"format": "okf-zip", "url": format!("{RELEASE}team.okf.zip"), "origin": "GENERATED",
             "roots": [], "size_bytes": 1, "sha256": "0".repeat(64)},
            {"format": "linkml-yaml", "url": FILE, "origin": "UPSTREAM",
             "roots": [FILE], "size_bytes": size_bytes, "sha256": sha256}
        ],
        "dependencies": [{"base_url": "https://hub.test/files/packages/acme/people/2.0/"}],
        "title": "Team",
        "published_at": "2026-12-01T00:00:00Z",
        "publisher": "Acme",
        "authors": [{"name": "Acme"}],
        "publishers": [{"name": "Acme"}],
        "original_sources": [],
        "licenses": ["Apache-2.0"]
    })
    .to_string()
    .into_bytes()
}

fn client(fake: &Fake) -> CatalogClient {
    CatalogClient::with_http(&CatalogConfig::default(), fake.clone()).unwrap()
}

#[test]
fn fetches_verifies_and_caches_the_release_file() {
    let bytes = team_linkml();
    let fake = Fake {
        bodies: Arc::new(BTreeMap::from([
            (RELEASE.to_string(), release(&hex(&bytes), 1)),
            (FILE.to_string(), bytes),
        ])),
        ..Default::default()
    };
    let cache = tempfile::tempdir().unwrap();
    let reference = format!("ohi:{RELEASE}");

    let first = fetch_with(&client(&fake), cache.path(), &reference).unwrap();
    assert!(first.path.starts_with(cache.path()));
    assert_eq!(first.path.file_name().unwrap(), "team.linkml.yaml");
    assert_eq!(
        first.warnings,
        ["ohi.dev: acme/team@1.0 builds on 1 ontology the engine did not fetch: https://hub.test/files/packages/acme/people/2.0/"]
    );
    let local =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linkml/team.linkml.yaml");
    assert_eq!(
        load_schema_with_warnings(&first.path).unwrap(),
        load_schema_with_warnings(&local).unwrap()
    );
    assert_eq!(*fake.asked.lock().unwrap(), [RELEASE, FILE]);

    // The second time the engine asks only for the release: the file is in the cache.
    let second = fetch_with(&client(&fake), cache.path(), &reference).unwrap();
    assert_eq!(second.path, first.path);
    assert_eq!(*fake.asked.lock().unwrap(), [RELEASE, FILE, RELEASE]);
}

#[test]
fn refuses_a_file_whose_hash_differs_from_the_release() {
    let fake = Fake {
        bodies: Arc::new(BTreeMap::from([
            (RELEASE.to_string(), release(&"a".repeat(64), 1)),
            (FILE.to_string(), team_linkml()),
        ])),
        ..Default::default()
    };
    let cache = tempfile::tempdir().unwrap();
    let e = fetch_with(&client(&fake), cache.path(), &format!("ohi:{RELEASE}"))
        .unwrap_err()
        .to_string();
    assert!(e.contains("but the release lists aaaa"), "{e}");
    assert_eq!(
        std::fs::read_dir(cache.path()).unwrap().count(),
        0,
        "nothing cached"
    );
}

#[test]
fn refuses_a_file_the_release_lists_as_over_the_download_limit() {
    let fake = Fake {
        bodies: Arc::new(BTreeMap::from([
            (
                RELEASE.to_string(),
                release(&hex(&team_linkml()), 600 << 20),
            ),
            (FILE.to_string(), team_linkml()),
        ])),
        ..Default::default()
    };
    let cache = tempfile::tempdir().unwrap();
    let e = fetch_with(&client(&fake), cache.path(), &format!("ohi:{RELEASE}"))
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("is 629145600 bytes; the limit is 536870912"),
        "{e}"
    );
    // The engine never asked for the file.
    assert_eq!(*fake.asked.lock().unwrap(), [RELEASE]);
}

#[test]
fn names_the_formats_a_release_has_when_the_one_asked_for_is_missing() {
    let fake = Fake {
        bodies: Arc::new(BTreeMap::from([(
            RELEASE.to_string(),
            release(&"a".repeat(64), 1),
        )])),
        ..Default::default()
    };
    let cache = tempfile::tempdir().unwrap();
    let e = fetch_with(
        &client(&fake),
        cache.path(),
        &format!("ohi:{RELEASE}#owl-turtle"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        e.contains("has no owl-turtle file (it has: okf-zip, linkml-yaml)"),
        "{e}"
    );
}
