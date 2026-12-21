//! Facts a picture, recording or video file states about itself, read without a model
//! from its embedded metadata ([`oa_convert::media_meta`]): who made it, when, where and
//! with what. The file becomes a `Photo`, `Recording` or `Video` linked to the `Device`
//! it was captured with (`CAPTURED_WITH`), the `Place` it was captured at
//! (`CAPTURED_AT`), the `Person` who made it (`CREATED_BY`) or holds its copyright
//! (`COPYRIGHT_HELD_BY`), its `Album` (`PART_OF`) and `Genre` (`HAS_GENRE`). Every fact
//! cites the tag it was read from (`exif:IFD0/Model`, `id3:TPE1`) as its `pointer`.

use std::collections::BTreeMap;

use oa_convert::media_meta::{MediaMeta, Tagged};
use oa_convert::{Graph, Locator};
use tracing::{debug, info};

use crate::ir::Modality;
use crate::preprocess::structured::prebuilt_from;
use crate::preprocess::{LocatedInput, Prebuilt, PreprocessedInput};
use crate::schema::{EntityTypeDef, OntologySchema, PropertyDef, RelationTypeDef};

/// The start of the `meta.warnings` line of a file whose metadata held a position.
pub const LOCATION_NOTE: &str = "carried GPS location";

/// The `meta.warnings` line for `n` files that carried a position (values never quoted).
pub fn location_warning(n: usize) -> String {
    format!(
        "{n} file{} {LOCATION_NOTE}; pass --no-location (HTTP/gRPC: options.no_location) to leave it out",
        if n == 1 { "" } else { "s" }
    )
}

/// Folds the per-file location lines of merged results into one line with their count.
pub fn collapse_location_warnings(warnings: &mut Vec<String>) {
    let mut n = 0usize;
    warnings.retain(|w| {
        let hit = w.contains(LOCATION_NOTE);
        if hit {
            n += w
                .split_whitespace()
                .next()
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(1);
        }
        !hit
    });
    if n > 0 {
        warnings.push(location_warning(n));
    }
}

/// The entity type of a media file.
fn media_type(modality: Modality) -> &'static str {
    match modality {
        Modality::Image => "Photo",
        Modality::Audio => "Recording",
        _ => "Video",
    }
}

/// The base name of `file` (`trip/IMG_1.jpg` -> `IMG_1.jpg`).
fn base(file: &str) -> &str {
    file.rsplit(['/', '\\']).next().unwrap_or(file)
}

/// Six decimals: about 0.1 m, the finest a phone's fix means.
fn round6(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

/// The holder named in a copyright line (`(c) 2024 Jane Doe. All rights reserved.` ->
/// `Jane Doe`), or `None` when no name is left.
fn copyright_holder(s: &str) -> Option<String> {
    let mut t = s.trim().to_string();
    for cut in ["all rights reserved", "some rights reserved"] {
        if let Some(i) = t.to_ascii_lowercase().find(cut) {
            t.truncate(i);
        }
    }
    let mut words: Vec<&str> = t.split_whitespace().collect();
    // Drop the leading marks and years.
    while let Some(w) = words.first() {
        let lw = w.to_ascii_lowercase();
        let lw = lw.trim_matches(|c: char| matches!(c, ',' | '.' | ':' | ';'));
        let is_mark = matches!(
            lw,
            "©" | "(c)" | "copyright" | "copr." | "copr" | "by" | "℗" | "(p)"
        );
        let is_year = !lw.is_empty()
            && lw
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '-' | '–' | ','));
        if is_mark
            || is_year
            || lw.starts_with('©') && lw.len() > 2 && lw[2..].chars().all(|c| c.is_ascii_digit())
        {
            words.remove(0);
        } else {
            break;
        }
    }
    let name = words
        .join(" ")
        .trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | ' '))
        .trim_start_matches('©')
        .trim()
        .to_string();
    (!name.is_empty() && name.chars().any(char::is_alphabetic) && name.chars().count() <= 120)
        .then_some(name)
}

fn locator(file: Option<&str>, at: &str) -> Locator {
    Locator {
        file: file.map(str::to_string),
        pointer: Some(at.to_string()),
        ..Locator::default()
    }
}

/// The graph of one file's metadata. `name` names the media node.
fn graph_of(m: &MediaMeta, modality: Modality, name: &str, file: Option<&str>) -> Graph {
    let mut g = Graph::default();
    let kind = media_type(modality);
    let media = "media".to_string();
    // The media node is cited by every tag that describes it.
    let cite_media = |g: &mut Graph, t: &dyn Fn() -> (String, String)| {
        let (at, raw) = t();
        g.node(media.clone(), kind, name, &locator(file, &at), &raw);
    };
    let mut props: Vec<(&str, serde_json::Value, String, String)> = Vec::new();
    let mut text = |key: &'static str, t: &Option<Tagged<String>>| {
        if let Some(t) = t {
            props.push((key, t.value.clone().into(), t.at.clone(), t.raw.clone()));
        }
    };
    text("captured_at", &m.captured_at);
    text("title", &m.title);
    text("description", &m.description);
    text("software", &m.software);
    text("date", &m.date);
    text("copyright", &m.copyright);
    text("modified_at", &m.modified_at);
    for (key, t) in [
        ("duration_ms", &m.duration_ms),
        ("width", &m.width),
        ("height", &m.height),
    ] {
        if let Some(t) = t {
            props.push((key, t.value.into(), t.at.clone(), t.raw.clone()));
        }
    }
    for (key, value, at, raw) in &props {
        cite_media(&mut g, &|| (at.clone(), raw.clone()));
        g.prop(&media, key, value.clone());
    }

    // The device: make and model, the model alone when it already names the maker.
    let device = match (&m.make, &m.model) {
        (Some(mk), Some(md)) => {
            let n = if md
                .value
                .to_lowercase()
                .starts_with(&mk.value.to_lowercase())
            {
                md.value.clone()
            } else {
                format!("{} {}", mk.value, md.value)
            };
            // The model names the device best: cited first, so a format that keeps one
            // location per entity keeps it.
            Some((n, vec![md, mk], md))
        }
        (Some(t), None) | (None, Some(t)) => Some((t.value.clone(), vec![t], t)),
        (None, None) => None,
    };
    if let Some((dev_name, tags, main)) = device {
        let key = format!("device:{}", dev_name.to_lowercase());
        for t in &tags {
            g.node(
                key.clone(),
                "Device",
                &dev_name,
                &locator(file, &t.at),
                &t.raw,
            );
        }
        if let Some(mk) = &m.make {
            g.prop(&key, "make", mk.value.clone());
        }
        if let Some(md) = &m.model {
            g.prop(&key, "model", md.value.clone());
        }
        if !g.has(&media) {
            cite_media(&mut g, &|| (main.at.clone(), main.raw.clone()));
        }
        g.edge(
            "CAPTURED_WITH",
            &media,
            &key,
            &locator(file, &main.at),
            &main.raw,
        );
    }

    if let Some(loc) = &m.location {
        let (la, lo) = (round6(loc.value.latitude), round6(loc.value.longitude));
        let place = format!("{la:.6}, {lo:.6}");
        let key = format!("place:{place}");
        g.node(
            key.clone(),
            "Place",
            &place,
            &locator(file, &loc.at),
            &loc.raw,
        );
        g.prop(&key, "latitude", la);
        g.prop(&key, "longitude", lo);
        if let Some(alt) = loc.value.altitude {
            g.prop(&key, "altitude", round6(alt));
        }
        if !g.has(&media) {
            cite_media(&mut g, &|| (loc.at.clone(), loc.raw.clone()));
        }
        g.edge(
            "CAPTURED_AT",
            &media,
            &key,
            &locator(file, &loc.at),
            &loc.raw,
        );
    }
    if let Some(p) = &m.place_name {
        let key = format!("place:{}", p.value.to_lowercase());
        g.node(
            key.clone(),
            "Place",
            &p.value,
            &locator(file, &p.at),
            &p.raw,
        );
        if !g.has(&media) {
            cite_media(&mut g, &|| (p.at.clone(), p.raw.clone()));
        }
        g.edge("CAPTURED_AT", &media, &key, &locator(file, &p.at), &p.raw);
    }

    let person = |g: &mut Graph, t: &Tagged<String>, value: &str| -> String {
        let key = format!("person:{}", value.to_lowercase());
        g.node(key.clone(), "Person", value, &locator(file, &t.at), &t.raw);
        key
    };
    for a in &m.artists {
        let key = person(&mut g, a, &a.value);
        if !g.has(&media) {
            cite_media(&mut g, &|| (a.at.clone(), a.raw.clone()));
        }
        g.edge("CREATED_BY", &media, &key, &locator(file, &a.at), &a.raw);
    }
    if let Some(c) = &m.copyright {
        if let Some(holder) = copyright_holder(&c.value) {
            let key = person(&mut g, c, &holder);
            if !g.has(&media) {
                cite_media(&mut g, &|| (c.at.clone(), c.raw.clone()));
            }
            g.edge(
                "COPYRIGHT_HELD_BY",
                &media,
                &key,
                &locator(file, &c.at),
                &c.raw,
            );
        }
    }

    if let Some(al) = &m.album {
        let key = format!("album:{}", al.value.to_lowercase());
        g.node(
            key.clone(),
            "Album",
            &al.value,
            &locator(file, &al.at),
            &al.raw,
        );
        if !g.has(&media) {
            cite_media(&mut g, &|| (al.at.clone(), al.raw.clone()));
        }
        g.edge("PART_OF", &media, &key, &locator(file, &al.at), &al.raw);
        if let Some(aa) = &m.album_artist {
            let p = person(&mut g, aa, &aa.value);
            g.edge("CREATED_BY", &key, &p, &locator(file, &aa.at), &aa.raw);
        }
    } else if let Some(aa) = &m.album_artist {
        // No album: the album artist made the recording.
        let p = person(&mut g, aa, &aa.value);
        if !g.has(&media) {
            cite_media(&mut g, &|| (aa.at.clone(), aa.raw.clone()));
        }
        g.edge("CREATED_BY", &media, &p, &locator(file, &aa.at), &aa.raw);
    }
    for ge in &m.genres {
        let key = format!("genre:{}", ge.value.to_lowercase());
        g.node(
            key.clone(),
            "Genre",
            &ge.value,
            &locator(file, &ge.at),
            &ge.raw,
        );
        if !g.has(&media) {
            cite_media(&mut g, &|| (ge.at.clone(), ge.raw.clone()));
        }
        g.edge("HAS_GENRE", &media, &key, &locator(file, &ge.at), &ge.raw);
    }
    g
}

pub(crate) fn prop(t: &str) -> PropertyDef {
    PropertyDef {
        prop_type: t.to_string(),
        required: false,
        description: None,
        enum_values: None,
        unit: None,
        aliases: Vec::new(),
    }
}

pub(crate) fn entity(
    name: &str,
    description: &str,
    props: &[(&str, &str)],
    keys: &[&str],
) -> EntityTypeDef {
    EntityTypeDef {
        name: name.to_string(),
        description: Some(description.to_string()),
        properties: props
            .iter()
            .map(|(k, t)| (k.to_string(), prop(t)))
            .collect::<BTreeMap<_, _>>(),
        keys: keys.iter().map(|k| k.to_string()).collect(),
        synonyms: Vec::new(),
        related_synonyms: Vec::new(),
        broad_synonyms: Vec::new(),
        narrow_synonyms: Vec::new(),
        label: None,
        iri: None,
        iri_source: None,
        same_as: Vec::new(),
        subclass_of: None,
        disjoint_with: Vec::new(),
        partition_key: Vec::new(),
        implied_name: false,
    }
}

pub(crate) fn relation(
    name: &str,
    source: &str,
    target: &str,
    description: &str,
) -> RelationTypeDef {
    RelationTypeDef {
        aliases: Vec::new(),
        roles: Default::default(),
        name: name.to_string(),
        description: Some(description.to_string()),
        source: source.to_string(),
        target: target.to_string(),
        properties: BTreeMap::new(),
        cardinality: None,
        label: None,
        iri: None,
        iri_source: None,
        same_as: Vec::new(),
        subclass_of: None,
        disjoint_with: Vec::new(),
        key_columns: Vec::new(),
        key_name: None,
        separator: None,
    }
}

/// The schema of the types used in `prebuilt`, for a result read without the caller's
/// schema: a `Device` is keyed by its make and model, so two files' cameras merge.
fn media_schema(prebuilt: &Prebuilt) -> OntologySchema {
    let media_props: &[(&str, &str)] = &[
        ("name", "string"),
        ("captured_at", "datetime"),
        ("duration_ms", "integer"),
        ("width", "integer"),
        ("height", "integer"),
        ("software", "string"),
        ("title", "string"),
        ("description", "string"),
        ("date", "string"),
        ("copyright", "string"),
        ("modified_at", "datetime"),
    ];
    let all = [
        entity(
            "Photo",
            "A picture file, described by its embedded metadata",
            media_props,
            &[],
        ),
        entity(
            "Recording",
            "An audio file, described by its embedded metadata",
            media_props,
            &[],
        ),
        entity(
            "Video",
            "A video file, described by its embedded metadata",
            media_props,
            &[],
        ),
        entity(
            "Device",
            "The camera, phone or recorder a file was captured with",
            &[("name", "string"), ("make", "string"), ("model", "string")],
            &["make", "model"],
        ),
        entity(
            "Place",
            "Where a file was captured",
            &[
                ("name", "string"),
                ("latitude", "number"),
                ("longitude", "number"),
                ("altitude", "number"),
            ],
            &[],
        ),
        entity(
            "Person",
            "A creator or copyright holder named in a file's tags",
            &[("name", "string")],
            &[],
        ),
        entity(
            "Album",
            "The album a recording belongs to",
            &[("name", "string")],
            &[],
        ),
        entity(
            "Genre",
            "A genre a file's tags name",
            &[("name", "string")],
            &[],
        ),
    ];
    let used: std::collections::HashSet<&str> = prebuilt
        .entities
        .iter()
        .map(|e| e.entity_type.as_str())
        .collect();
    let entity_types: Vec<EntityTypeDef> = all
        .into_iter()
        .filter(|t| used.contains(t.name.as_str()))
        .collect();
    let mut relation_types: Vec<RelationTypeDef> = Vec::new();
    let types: std::collections::HashMap<&str, &str> = prebuilt
        .entities
        .iter()
        .map(|e| (e.id.as_str(), e.entity_type.as_str()))
        .collect();
    for r in &prebuilt.relations {
        let (Some(s), Some(t)) = (
            types.get(r.source_id.as_str()),
            types.get(r.target_id.as_str()),
        ) else {
            continue;
        };
        if relation_types
            .iter()
            .any(|x| x.name == r.relation_type && x.source == *s && x.target == *t)
        {
            continue;
        }
        let description = match r.relation_type.as_str() {
            "CAPTURED_WITH" => "The device a file was captured with",
            "CAPTURED_AT" => "Where a file was captured",
            "CREATED_BY" => "Who a file's tags name as its creator",
            "COPYRIGHT_HELD_BY" => "Who a file's copyright tag names",
            "PART_OF" => "The album a recording belongs to",
            "HAS_GENRE" => "A genre a file's tags name",
            _ => "",
        };
        relation_types.push(relation(&r.relation_type, s, t, description));
    }
    OntologySchema {
        entity_types,
        relation_types,
        constraints: Vec::new(),
        saved_queries: Vec::new(),
    }
}

/// An empty part of the file's own modality, for facts read without a model.
fn facts_part(modality: Modality, detected_mime: &str) -> LocatedInput {
    LocatedInput::new(
        PreprocessedInput {
            columns: None,
            table_name: None,
            modality,
            detected_mime: detected_mime.to_string(),
            duration_ms: None,
            chunks: Vec::new(),
        },
        None,
    )
}

/// The part that carries a media file's metadata facts, or `None` when its metadata
/// says nothing. `file` names the file (its base name names the media node); with
/// `no_location` no position or place is read. Logs the tags read and why a file gave
/// nothing.
pub fn metadata_part(
    data: &[u8],
    modality: Modality,
    detected_mime: &str,
    file: Option<&str>,
    no_location: bool,
) -> Option<LocatedInput> {
    let file = file.filter(|f| !f.is_empty());
    let mut m = match oa_convert::media_meta::read(data) {
        Ok(m) => m,
        Err(e) => {
            debug!(file = file.unwrap_or(""), mime = detected_mime, error = %e, "media metadata not read");
            return None;
        }
    };
    let had_location = m.has_location();
    if no_location && had_location {
        m.strip_location();
        info!(
            file = file.unwrap_or(""),
            "media location dropped: no_location is set"
        );
    }
    if m.is_empty() {
        info!(
            file = file.unwrap_or(""),
            container = m.container,
            tags = m.tags_read,
            notes = m.notes.len(),
            result = "no metadata",
            "media metadata skipped"
        );
        return None;
    }
    let name = file
        .map(base)
        .map(str::to_string)
        .unwrap_or_else(|| format!("untitled {}", media_type(modality).to_lowercase()));
    let g = graph_of(&m, modality, &name, file);
    let mut prebuilt = prebuilt_from(&g);
    // The facts come from a picture, recording or video, not from text.
    for p in prebuilt
        .entities
        .iter_mut()
        .flat_map(|e| e.provenance.iter_mut())
        .chain(
            prebuilt
                .relations
                .iter_mut()
                .flat_map(|r| r.provenance.iter_mut()),
        )
    {
        p.modality = modality;
    }
    prebuilt.schema = Some(media_schema(&prebuilt));
    if m.has_location() {
        prebuilt.notes.push(location_warning(1));
    }
    for n in &m.notes {
        prebuilt
            .notes
            .push(format!("{}: {n}", file.unwrap_or("media")));
    }
    info!(
        file = file.unwrap_or(""),
        container = m.container,
        tags = m.tags_read,
        entities = prebuilt.entities.len(),
        relations = prebuilt.relations.len(),
        location = m.has_location(),
        "media metadata read without a model"
    );
    let mut part = facts_part(modality, detected_mime);
    part.prebuilt = Some(prebuilt);
    Some(part)
}

/// The part of a media file read without decoding it (offline: no model reads pixels or
/// sound): its metadata facts, or an empty result that says there was nothing to read.
pub fn metadata_only(
    data: &[u8],
    modality: Modality,
    detected_mime: &str,
    file: Option<&str>,
    no_location: bool,
) -> LocatedInput {
    if let Some(p) = metadata_part(data, modality, detected_mime, file, no_location) {
        return p;
    }
    let label = file.filter(|f| !f.is_empty()).unwrap_or(match modality {
        Modality::Image => "picture",
        Modality::Audio => "recording",
        _ => "video",
    });
    let mut part = facts_part(modality, detected_mime);
    part.prebuilt = Some(Prebuilt {
        notes: vec![format!(
            "{label}: no embedded metadata to read offline (its pixels or sound need a model)"
        )],
        ..Prebuilt::default()
    });
    part
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copyright_holder_is_the_name() {
        assert_eq!(
            copyright_holder("(c) 2024 Jane Doe").as_deref(),
            Some("Jane Doe")
        );
        assert_eq!(
            copyright_holder("Copyright 2019-2024 Acme Photo Co. All rights reserved.").as_deref(),
            Some("Acme Photo Co")
        );
        assert_eq!(copyright_holder("©2024 Kim").as_deref(), Some("Kim"));
        assert_eq!(copyright_holder("© 2024").as_deref(), None);
    }

    #[test]
    fn location_lines_fold_into_a_count() {
        let mut w = vec![
            location_warning(1),
            "other".to_string(),
            location_warning(1),
            location_warning(2),
        ];
        collapse_location_warnings(&mut w);
        assert_eq!(w, vec!["other".to_string(), location_warning(4)]);
    }
}
