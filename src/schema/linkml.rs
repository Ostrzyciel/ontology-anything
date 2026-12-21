//! LinkML schemas (<https://linkml.io>), in YAML or JSON, as `--schema`.
//!
//! A class is an entity type (`is_a` its `subclass_of`; `mixins` are folded into the
//! classes that use them, as ohi's Neo4j generator does). A slot whose range is a class is
//! a relation type named after the slot in UPPER_SNAKE (`works_for` -> `WORKS_FOR`): a
//! single-valued one is `many_to_one`, a `multivalued` one `many_to_many`, `required` and
//! `minimum_cardinality` / `maximum_cardinality` a `relation_count` rule, and `inverse`,
//! `symmetric`, `transitive`, `asymmetric` and `irreflexive` the matching rules. Any other
//! slot is a property: `identifier` and `key` make it a key, `required` required, an enum
//! range its `enum_values`, `pattern` and `minimum_value` / `maximum_value` its `pattern`
//! and `range` rules. `slot_usage` and `attributes` refine a class's own slots.
//!
//! A class with `represents_relationship: true` is a relation type, not an entity type
//! (MOL-120): its slots with a `relational_role` are the relation's roles (`SUBJECT`
//! first, `OBJECT` second, the others in slot order), each role's `range` its entity
//! type, and `required`, `multivalued`, `minimum_cardinality`, `maximum_cardinality` and
//! `exact_cardinality` (also from `slot_usage`) the role's counts; its other slots are
//! the relation's properties. Two roles make a binary relation with `properties`, three
//! or more an n-ary one with `roles`. The relation keeps the class's name, as Meta
//! Ontology Lean names the reified relation it reads from the same file.
//!
//! Whatever has no place in the schema is never dropped silently: it comes back as one
//! warning per kind (`LinkML schema: abstract not read (1): Party`).

use std::collections::HashSet;

use serde_json::{json, Value};
use serde_yaml::{Mapping, Value as Y};

use super::turtle::upper_snake;
use super::{
    EntityTypeDef, IriSource, OntologySchema, PropertyDef, RelationTypeDef, RoleDef,
    SchemaConstraint,
};

const SOURCE: &str = "LinkML schema";

/// True when `v` is a LinkML schema: a `classes`, `slots` or `enums` section with the
/// schema header LinkML requires (`id` or `name`), or `prefixes` / `default_range`.
pub fn looks_like_linkml(v: &Value) -> bool {
    let Some(m) = v.as_object() else {
        return false;
    };
    if m.contains_key("entity_types") || m.contains_key("relation_types") {
        return false;
    }
    let section = |k: &str| m.get(k).is_some_and(Value::is_object);
    let header = m.get("id").is_some_and(Value::is_string)
        || m.get("name").is_some_and(Value::is_string)
        || m.contains_key("prefixes")
        || m.contains_key("default_range");
    header && (section("classes") || section("slots") || section("enums"))
}

/// Kinds of rule the schema could not hold, each with the places it was found.
pub(super) struct Unread {
    source: &'static str,
    kinds: Vec<(String, Vec<String>)>,
}

impl Unread {
    pub(super) fn new(source: &'static str) -> Self {
        Self {
            source,
            kinds: Vec::new(),
        }
    }

    pub(super) fn add(&mut self, kind: impl Into<String>, item: impl Into<String>) {
        let (kind, item) = (kind.into(), item.into());
        match self.kinds.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, items)) => {
                if !items.contains(&item) {
                    items.push(item);
                }
            }
            None => self.kinds.push((kind, vec![item])),
        }
    }

    pub(super) fn warnings(self) -> Vec<String> {
        let source = self.source;
        self.kinds
            .into_iter()
            .map(|(kind, items)| {
                let shown: Vec<&str> = items.iter().take(5).map(String::as_str).collect();
                let more = if items.len() > shown.len() {
                    "; ..."
                } else {
                    ""
                };
                format!(
                    "{source}: {kind} not read ({}): {}{more}",
                    items.len(),
                    shown.join("; ")
                )
            })
            .collect()
    }
}

/// The text of a scalar (keys of `permissible_values` may be numbers).
pub(super) fn text(v: &Y) -> Option<String> {
    match v {
        Y::String(s) => Some(s.clone()),
        Y::Number(n) => Some(n.to_string()),
        Y::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub(super) fn str_at(m: &Mapping, k: &str) -> Option<String> {
    m.get(k).and_then(text).filter(|s| !s.trim().is_empty())
}

pub(super) fn bool_at(m: &Mapping, k: &str) -> bool {
    m.get(k).and_then(Y::as_bool).unwrap_or(false)
}

/// A list of names, or one name.
pub(super) fn names_at(m: &Mapping, k: &str) -> Vec<String> {
    match m.get(k) {
        Some(Y::Sequence(s)) => s.iter().filter_map(text).collect(),
        Some(v) => text(v).into_iter().collect(),
        None => Vec::new(),
    }
}

/// The entries of a mapping in file order; a missing body (`Person:`) is empty.
pub(super) fn entries(v: Option<&Y>) -> Vec<(String, Mapping)> {
    let Some(Y::Mapping(m)) = v else {
        return Vec::new();
    };
    m.iter()
        .filter_map(|(k, v)| {
            let body = match v {
                Y::Mapping(b) => b.clone(),
                _ => Mapping::new(),
            };
            Some((text(k)?, body))
        })
        .collect()
}

pub(super) fn keys_of(m: &Mapping) -> impl Iterator<Item = String> + '_ {
    m.keys().filter_map(text)
}

/// `top`'s keys written over `base`.
fn overlay(base: &mut Mapping, top: &Mapping) {
    for (k, v) in top {
        base.insert(k.clone(), v.clone());
    }
}

/// Slot keys a child slot (`is_a`, `mixins`) takes from its parent.
const INHERITED_SLOT_KEYS: &[&str] = &[
    "range",
    "required",
    "recommended",
    "multivalued",
    "inlined",
    "inlined_as_list",
    "pattern",
    "minimum_value",
    "maximum_value",
    "minimum_cardinality",
    "maximum_cardinality",
    "unit",
    "any_of",
];

const TOP_KEYS: &[&str] = &[
    "id",
    "name",
    "prefixes",
    "default_prefix",
    "default_range",
    "imports",
    "classes",
    "slots",
    "enums",
    "types",
];
const CLASS_KEYS: &[&str] = &[
    "name",
    "abstract",
    "description",
    "is_a",
    "mixins",
    "mixin",
    "slots",
    "attributes",
    "slot_usage",
    "class_uri",
    "aliases",
    "exact_mappings",
    "disjoint_with",
    "unique_keys",
    "represents_relationship",
];
/// Slot keys read on every slot; the relation-only ones are told apart where used.
const SLOT_KEYS: &[&str] = &[
    "name",
    "range",
    "required",
    "identifier",
    "key",
    "description",
    "pattern",
    "minimum_value",
    "maximum_value",
    "unit",
    "aliases",
    "domain",
    "multivalued",
    "is_a",
    "mixins",
];
/// Slot keys only a relation (a slot whose range is a class) has a place for.
const RELATION_SLOT_KEYS: &[&str] = &[
    "slot_uri",
    "exact_mappings",
    "inverse",
    "symmetric",
    "transitive",
    "asymmetric",
    "irreflexive",
    "minimum_cardinality",
    "maximum_cardinality",
];
const TYPE_KEYS: &[&str] = &["name", "typeof", "base", "uri", "repr"];

/// What a slot's range is.
enum Range {
    Class(String),
    Enum(String),
    Value(&'static str),
}

struct Reader {
    prefixes: Vec<(String, String)>,
    default_range: String,
    classes: Vec<(String, Mapping)>,
    slots: Vec<(String, Mapping)>,
    enums: Vec<(String, Mapping)>,
    types: Vec<(String, Mapping)>,
    unread: Unread,
    /// Enums some slot uses.
    used_enums: HashSet<String>,
}

impl Reader {
    fn class(&self, name: &str) -> Option<&Mapping> {
        self.classes.iter().find(|(n, _)| n == name).map(|(_, m)| m)
    }

    fn is_mixin(&self, name: &str) -> bool {
        self.class(name).is_some_and(|m| bool_at(m, "mixin"))
    }

    /// A class that becomes a relation type (`represents_relationship: true`).
    fn is_relationship(&self, name: &str) -> bool {
        self.class(name)
            .is_some_and(|m| bool_at(m, "represents_relationship"))
    }

    /// A class that becomes an entity type.
    fn is_entity(&self, name: &str) -> bool {
        self.class(name).is_some() && !self.is_mixin(name) && !self.is_relationship(name)
    }

    /// `schema:Person` -> `http://schema.org/Person` when the prefix is declared.
    fn expand(&self, curie: &str) -> String {
        if curie.contains("://") {
            return curie.to_string();
        }
        if let Some((p, local)) = curie.split_once(':') {
            if let Some((_, base)) = self.prefixes.iter().find(|(n, _)| n == p) {
                return format!("{base}{local}");
            }
        }
        curie.to_string()
    }

    /// A global slot's definition with what its `is_a` and `mixins` parents pass down.
    fn slot_def(&self, name: &str, seen: &mut Vec<String>) -> Option<Mapping> {
        let own = self.slots.iter().find(|(n, _)| n == name).map(|(_, m)| m)?;
        if seen.iter().any(|s| s == name) {
            return Some(own.clone());
        }
        seen.push(name.to_string());
        let mut def = Mapping::new();
        let parents = str_at(own, "is_a")
            .into_iter()
            .chain(names_at(own, "mixins"));
        for p in parents {
            if let Some(pd) = self.slot_def(&p, seen) {
                for k in INHERITED_SLOT_KEYS {
                    if let Some(v) = pd.get(*k) {
                        def.insert(Y::from(*k), v.clone());
                    }
                }
            }
        }
        seen.pop();
        overlay(&mut def, own);
        Some(def)
    }

    /// Every slot of class `name` with its definition there (inherited ones included),
    /// in order: the `is_a` parent's, the mixins', then the class's own.
    fn class_slots(&self, name: &str, seen: &mut Vec<String>) -> Vec<(String, Mapping)> {
        let Some(c) = self.class(name) else {
            return Vec::new();
        };
        if seen.iter().any(|s| s == name) || seen.len() > self.classes.len() {
            return Vec::new();
        }
        seen.push(name.to_string());
        let mut out: Vec<(String, Mapping)> = Vec::new();
        let upsert = |out: &mut Vec<(String, Mapping)>, n: &str, d: &Mapping, keep: bool| match out
            .iter_mut()
            .find(|(k, _)| k == n)
        {
            Some((_, cur)) if !keep => overlay(cur, d),
            Some(_) => {}
            None => out.push((n.to_string(), d.clone())),
        };
        let parents = str_at(c, "is_a").into_iter().chain(names_at(c, "mixins"));
        for p in parents {
            for (n, d) in self.class_slots(&p, seen) {
                upsert(&mut out, &n, &d, false);
            }
        }
        for s in names_at(c, "slots") {
            let def = self.slot_def(&s, &mut Vec::new()).unwrap_or_default();
            upsert(&mut out, &s, &def, true);
        }
        for (a, d) in entries(c.get("attributes")) {
            upsert(&mut out, &a, &d, false);
        }
        for (s, u) in entries(c.get("slot_usage")) {
            if !out.iter().any(|(k, _)| *k == s) {
                let def = self.slot_def(&s, &mut Vec::new()).unwrap_or_default();
                out.push((s.clone(), def));
            }
            upsert(&mut out, &s, &u, false);
        }
        seen.pop();
        out
    }

    /// The slots class `name` states itself (or takes from a mixin), not those it only
    /// inherits from its `is_a` parent unchanged.
    fn own_slot_names(&self, name: &str) -> Vec<String> {
        let Some(c) = self.class(name) else {
            return Vec::new();
        };
        let mut own: Vec<String> = Vec::new();
        let mut push = |s: String| {
            if !own.contains(&s) {
                own.push(s);
            }
        };
        // An `is_a` parent that is a mixin is folded in like one.
        let mixins = str_at(c, "is_a")
            .filter(|p| self.is_mixin(p))
            .into_iter()
            .chain(names_at(c, "mixins"));
        for m in mixins {
            for (s, _) in self.class_slots(&m, &mut Vec::new()) {
                push(s);
            }
        }
        names_at(c, "slots").into_iter().for_each(&mut push);
        entries(c.get("attributes"))
            .into_iter()
            .for_each(|(a, _)| push(a));
        entries(c.get("slot_usage"))
            .into_iter()
            .for_each(|(s, _)| push(s));
        own
    }

    /// The entity-type parent of a class (its `is_a`, unless that is a mixin).
    fn parent(&self, name: &str) -> Option<String> {
        let p = str_at(self.class(name)?, "is_a")?;
        self.is_entity(&p).then_some(p)
    }

    fn range_of(&mut self, def: &Mapping, at: &str) -> Range {
        if def.contains_key("any_of")
            || def.contains_key("exactly_one_of")
            || def.contains_key("all_of")
            || def.contains_key("none_of")
        {
            self.unread.add("`any_of` / `exactly_one_of` range", at);
        }
        let raw = str_at(def, "range").unwrap_or_else(|| self.default_range.clone());
        let r = raw.strip_prefix("linkml:").unwrap_or(&raw).to_string();
        if self.is_entity(&r) {
            return Range::Class(r);
        }
        if self.enums.iter().any(|(n, _)| *n == r) {
            self.used_enums.insert(r.clone());
            return Range::Enum(r);
        }
        if self.class(&r).is_some() {
            let what = if self.is_relationship(&r) {
                "range on a relationship class"
            } else {
                "range on a mixin class"
            };
            self.unread.add(what, format!("{at}: {r}"));
            return Range::Value("string");
        }
        Range::Value(self.value_type(&r, at, &mut Vec::new()))
    }

    /// The property type of a LinkML type: a built-in one, or a `types:` entry through
    /// its `typeof`, `base` or `uri`.
    fn value_type(&mut self, t: &str, at: &str, seen: &mut Vec<String>) -> &'static str {
        match t.to_ascii_lowercase().as_str() {
            "string" | "str" | "uri" | "uriorcurie" | "curie" | "ncname" | "objectidentifier"
            | "nodeidentifier" | "jsonpointer" | "jsonpath" | "sparqlpath" => return "string",
            "integer" | "int" => return "integer",
            "float" | "double" | "decimal" => return "number",
            "boolean" | "bool" => return "boolean",
            "date" | "xsddate" => return "date",
            "datetime" | "xsddatetime" => return "datetime",
            _ => {}
        }
        if let Some(def) = self
            .types
            .iter()
            .find(|(n, _)| n == t)
            .map(|(_, m)| m.clone())
        {
            if !seen.iter().any(|s| s == t) {
                seen.push(t.to_string());
                if let Some(parent) = str_at(&def, "typeof") {
                    return self.value_type(&parent, at, seen);
                }
                let base = str_at(&def, "base").unwrap_or_default();
                let by_base = match base.as_str() {
                    "str" => Some("string"),
                    "int" => Some("integer"),
                    "float" | "Decimal" | "double" => Some("number"),
                    "Bool" | "bool" => Some("boolean"),
                    "XSDDate" => Some("date"),
                    "XSDDateTime" => Some("datetime"),
                    _ => None,
                };
                if let Some(ty) = by_base {
                    return ty;
                }
                let uri = self.expand(&str_at(&def, "uri").unwrap_or_default());
                if let Some(ty) = super::turtle::xsd_type(&uri) {
                    return ty;
                }
            }
        }
        // `time`, `date_or_datetime`, `Any` and unknown types have no property type here.
        self.unread.add(
            "range with no property type (read as string)",
            format!("{at}: {t}"),
        );
        "string"
    }

    fn enum_values(&mut self, name: &str) -> Vec<String> {
        let Some(def) = self
            .enums
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, m)| m.clone())
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        match def.get("permissible_values") {
            Some(Y::Mapping(m)) => {
                for (k, v) in m {
                    let Some(value) = text(k) else { continue };
                    if let Y::Mapping(pv) = v {
                        for key in keys_of(pv).filter(|k| k != "text") {
                            self.unread.add(
                                format!("permissible value `{key}`"),
                                format!("{name}.{value}"),
                            );
                        }
                    }
                    out.push(value);
                }
            }
            Some(Y::Sequence(s)) => out.extend(
                s.iter()
                    .filter_map(|v| text(v).or_else(|| v.get("text").and_then(text))),
            ),
            _ => {}
        }
        out
    }

    /// Warns of each key of `def` outside `known`.
    fn unknown_keys(&mut self, def: &Mapping, known: &[&str], what: &str, at: &str) {
        for k in keys_of(def) {
            if !known.contains(&k.as_str()) {
                self.unread.add(format!("{what} `{k}`"), at);
            }
        }
    }
}

/// Reads a LinkML schema (YAML or JSON text) into a schema and one warning per kind of
/// rule it could not hold.
pub fn schema_from_linkml_text(raw: &str) -> Result<(OntologySchema, Vec<String>), String> {
    let doc: Y = serde_yaml::from_str(raw).map_err(|e| e.to_string())?;
    schema_from_linkml(&doc)
}

/// [`schema_from_linkml_text`] on a parsed document.
pub fn schema_from_linkml(doc: &Y) -> Result<(OntologySchema, Vec<String>), String> {
    let Y::Mapping(top) = doc else {
        return Err("a LinkML schema is a mapping".into());
    };
    let prefixes = entries_or_text(top.get("prefixes"));
    let mut r = Reader {
        prefixes,
        default_range: str_at(top, "default_range").unwrap_or_else(|| "string".into()),
        classes: entries(top.get("classes")),
        slots: entries(top.get("slots")),
        enums: entries(top.get("enums")),
        types: entries(top.get("types")),
        unread: Unread::new(SOURCE),
        used_enums: HashSet::new(),
    };
    for k in keys_of(top) {
        if !TOP_KEYS.contains(&k.as_str()) {
            r.unread.add("schema key", k);
        }
    }
    for i in names_at(top, "imports") {
        if !i.starts_with("linkml:") {
            r.unread.add("import (not fetched)", i);
        }
    }
    if r.classes.is_empty() {
        return Err("no LinkML `classes` found".into());
    }

    let mut entity_types: Vec<EntityTypeDef> = Vec::new();
    let mut raw_relations: Vec<RelationTypeDef> = Vec::new();
    let mut constraints: Vec<SchemaConstraint> = Vec::new();
    fn push_constraint(c: SchemaConstraint, cs: &mut Vec<SchemaConstraint>) {
        if !cs.contains(&c) {
            cs.push(c);
        }
    }
    let mut used_slots: HashSet<String> = HashSet::new();

    // Global slots no class uses join the class their `domain` names.
    let mut by_domain: Vec<(String, String)> = Vec::new();
    {
        let classes: Vec<String> = r.classes.iter().map(|(n, _)| n.clone()).collect();
        let mut listed: HashSet<String> = HashSet::new();
        for c in &classes {
            listed.extend(
                r.class_slots(c, &mut Vec::new())
                    .into_iter()
                    .map(|(s, _)| s),
            );
        }
        for (s, def) in &r.slots {
            if listed.contains(s) {
                continue;
            }
            match str_at(def, "domain").filter(|d| r.is_entity(d)) {
                Some(d) => by_domain.push((d, s.clone())),
                None => r.unread.add("slot used by no class", s.clone()),
            }
        }
    }

    let class_names: Vec<String> = r.classes.iter().map(|(n, _)| n.clone()).collect();
    for cname in &class_names {
        let c = r.class(cname).cloned().unwrap_or_default();
        r.unknown_keys(&c, CLASS_KEYS, "class", cname);
        if r.is_mixin(cname) {
            // A mixin is folded into its users: only its slots carry over.
            for k in keys_of(&c) {
                if ![
                    "name",
                    "mixin",
                    "is_a",
                    "mixins",
                    "slots",
                    "attributes",
                    "slot_usage",
                ]
                .contains(&k.as_str())
                    && CLASS_KEYS.contains(&k.as_str())
                {
                    r.unread.add(format!("mixin class `{k}`"), cname.clone());
                }
            }
            continue;
        }
        if bool_at(&c, "represents_relationship") {
            if let Some(rel) = relationship(&mut r, cname, &c, &mut used_slots) {
                raw_relations.push(rel);
                continue;
            }
        }
        if bool_at(&c, "abstract") {
            r.unread.add("abstract", cname.clone());
        }
        if let Some(p) = str_at(&c, "is_a").filter(|p| r.class(p).is_none()) {
            r.unread
                .add("`is_a` on an undefined class", format!("{cname}: {p}"));
        }
        let inherited: Vec<(String, Mapping)> = r
            .parent(cname)
            .map(|p| r.class_slots(&p, &mut Vec::new()))
            .unwrap_or_default();
        let all = r.class_slots(cname, &mut Vec::new());
        let mut own = r.own_slot_names(cname);
        own.extend(
            by_domain
                .iter()
                .filter(|(d, _)| d == cname)
                .map(|(_, s)| s.clone()),
        );

        let mut et = EntityTypeDef {
            name: cname.clone(),
            description: str_at(&c, "description"),
            properties: Default::default(),
            keys: Vec::new(),
            synonyms: names_at(&c, "aliases"),
            related_synonyms: Vec::new(),
            broad_synonyms: Vec::new(),
            narrow_synonyms: Vec::new(),
            label: None,
            iri: str_at(&c, "class_uri").map(|u| r.expand(&u)),
            iri_source: None,
            same_as: names_at(&c, "exact_mappings")
                .iter()
                .map(|m| r.expand(m))
                .collect(),
            subclass_of: r.parent(cname),
            disjoint_with: Vec::new(),
            partition_key: Vec::new(),
            implied_name: false,
        };
        if et.iri.is_some() {
            et.iri_source = Some(IriSource::User);
        }
        for d in names_at(&c, "disjoint_with") {
            if r.is_entity(&d) {
                et.disjoint_with.push(d);
            } else {
                r.unread.add(
                    "`disjoint_with` an undefined class",
                    format!("{cname}: {d}"),
                );
            }
        }

        for sname in own {
            used_slots.insert(sname.clone());
            let def = match all.iter().find(|(n, _)| *n == sname) {
                Some((_, d)) => d.clone(),
                None => r.slot_def(&sname, &mut Vec::new()).unwrap_or_default(),
            };
            let at = format!("{cname}.{sname}");
            if def.is_empty() && !r.slots.iter().any(|(n, _)| *n == sname) {
                r.unread
                    .add("slot with no definition (read as string)", at.clone());
            }
            let from_parent = inherited.iter().find(|(n, _)| *n == sname);
            match r.range_of(&def, &at) {
                Range::Class(target) => {
                    let rel = upper_snake(&sname);
                    let mut min = def.get("minimum_cardinality").and_then(Y::as_u64);
                    let max = def.get("maximum_cardinality").and_then(Y::as_u64);
                    if bool_at(&def, "required") {
                        min = Some(min.unwrap_or(0).max(1));
                    }
                    if min.is_some() || max.is_some() {
                        let mut params = json!({ "relation": rel });
                        if let Some(m) = min {
                            params["min"] = json!(m);
                        }
                        if let Some(m) = max {
                            params["max"] = json!(m);
                        }
                        push_constraint(
                            SchemaConstraint {
                                kind: "relation_count".into(),
                                target: cname.clone(),
                                params,
                            },
                            &mut constraints,
                        );
                    }
                    for key in ["symmetric", "transitive", "asymmetric", "irreflexive"] {
                        if bool_at(&def, key) {
                            push_constraint(
                                SchemaConstraint {
                                    kind: key.into(),
                                    target: rel.clone(),
                                    params: Value::Null,
                                },
                                &mut constraints,
                            );
                        }
                    }
                    for key in keys_of(&def) {
                        if !SLOT_KEYS.contains(&key.as_str())
                            && !RELATION_SLOT_KEYS.contains(&key.as_str())
                        {
                            r.unread.add(format!("slot `{key}`"), at.clone());
                        }
                    }
                    for key in [
                        "identifier",
                        "key",
                        "pattern",
                        "minimum_value",
                        "maximum_value",
                        "unit",
                    ] {
                        if def.contains_key(key) {
                            r.unread
                                .add(format!("`{key}` on a relation slot"), at.clone());
                        }
                    }
                    if let Some(inv) = str_at(&def, "inverse") {
                        let inv_def = r.slot_def(&inv, &mut Vec::new()).unwrap_or_default();
                        if matches!(r.range_of(&inv_def, &inv), Range::Class(_)) {
                            push_constraint(
                                SchemaConstraint {
                                    kind: "inverse_of".into(),
                                    target: rel.clone(),
                                    params: json!({ "relation": upper_snake(&inv) }),
                                },
                                &mut constraints,
                            );
                        } else {
                            r.unread
                                .add("`inverse` of a slot that is no relation", at.clone());
                        }
                    }
                    if let Some((_, pd)) = from_parent {
                        // `slot_usage` on an inherited relation: the parent's relation
                        // already applies; only its rules are new here.
                        if str_at(pd, "range") != str_at(&def, "range") {
                            r.unread
                                .add("`slot_usage` range of an inherited relation", at);
                        }
                        continue;
                    }
                    let subclass_of = str_at(&def, "is_a").and_then(|p| {
                        let pd = r.slot_def(&p, &mut Vec::new())?;
                        matches!(r.range_of(&pd, &p), Range::Class(_)).then(|| upper_snake(&p))
                    });
                    raw_relations.push(RelationTypeDef {
                        aliases: Vec::new(),
                        roles: Default::default(),
                        name: rel,
                        description: str_at(&def, "description"),
                        source: cname.clone(),
                        target,
                        properties: Default::default(),
                        cardinality: Some(
                            if bool_at(&def, "multivalued") {
                                "many_to_many"
                            } else {
                                "many_to_one"
                            }
                            .into(),
                        ),
                        label: None,
                        iri: str_at(&def, "slot_uri").map(|u| r.expand(&u)),
                        iri_source: def.contains_key("slot_uri").then_some(IriSource::User),
                        same_as: names_at(&def, "exact_mappings")
                            .iter()
                            .map(|m| r.expand(m))
                            .collect(),
                        subclass_of,
                        disjoint_with: Vec::new(),
                        key_columns: Vec::new(),
                        key_name: None,
                        separator: None,
                    });
                }
                range => {
                    for key in keys_of(&def) {
                        if RELATION_SLOT_KEYS.contains(&key.as_str()) {
                            r.unread.add(format!("`{key}` on a value slot"), at.clone());
                        } else if !SLOT_KEYS.contains(&key.as_str()) {
                            r.unread.add(format!("slot `{key}`"), at.clone());
                        }
                    }
                    if bool_at(&def, "multivalued") {
                        r.unread.add(
                            "`multivalued` on a value slot (read as one value)",
                            at.clone(),
                        );
                    }
                    if str_at(&def, "is_a").is_some() {
                        r.unread.add("`is_a` between value slots", at.clone());
                    }
                    let (prop_type, enum_values) = match range {
                        Range::Enum(e) => ("string".to_string(), Some(r.enum_values(&e))),
                        Range::Value(t) => (t.to_string(), None),
                        Range::Class(_) => unreachable!(),
                    };
                    let is_key = bool_at(&def, "identifier") || bool_at(&def, "key");
                    if is_key && !et.keys.contains(&sname) {
                        et.keys.push(sname.clone());
                    }
                    if let Some(p) = str_at(&def, "pattern") {
                        push_constraint(
                            SchemaConstraint {
                                kind: "pattern".into(),
                                target: at.clone(),
                                params: json!({ "pattern": p }),
                            },
                            &mut constraints,
                        );
                    }
                    let (min, max) = (def.get("minimum_value"), def.get("maximum_value"));
                    if min.is_some() || max.is_some() {
                        let mut params = json!({});
                        if let Some(m) = min {
                            params["min"] = serde_json::to_value(m).unwrap_or(Value::Null);
                        }
                        if let Some(m) = max {
                            params["max"] = serde_json::to_value(m).unwrap_or(Value::Null);
                        }
                        push_constraint(
                            SchemaConstraint {
                                kind: "range".into(),
                                target: at.clone(),
                                params,
                            },
                            &mut constraints,
                        );
                    }
                    let unit = match def.get("unit") {
                        Some(Y::Mapping(u)) => ["ucum_code", "symbol", "iri", "descriptive_name"]
                            .iter()
                            .find_map(|k| str_at(u, k)),
                        Some(v) => text(v),
                        None => None,
                    };
                    et.properties.insert(
                        sname.clone(),
                        PropertyDef {
                            prop_type,
                            // An identifier is required in LinkML.
                            required: bool_at(&def, "required") || is_key,
                            description: str_at(&def, "description"),
                            enum_values,
                            unit,
                            aliases: names_at(&def, "aliases"),
                        },
                    );
                }
            }
        }

        for (kname, uk) in entries(c.get("unique_keys")) {
            let slots = names_at(&uk, "unique_key_slots");
            match slots.as_slice() {
                [s] => push_constraint(
                    SchemaConstraint {
                        kind: "unique".into(),
                        target: format!("{cname}.{s}"),
                        params: Value::Null,
                    },
                    &mut constraints,
                ),
                _ => r.unread.add(
                    "`unique_keys` over several slots",
                    format!("{cname}.{kname}"),
                ),
            }
        }
        entity_types.push(et);
    }

    let enum_names: Vec<String> = r.enums.iter().map(|(n, _)| n.clone()).collect();
    for e in enum_names {
        let def = r
            .enums
            .iter()
            .find(|(n, _)| *n == e)
            .map(|(_, m)| m.clone())
            .unwrap_or_default();
        r.unknown_keys(&def, &["name", "permissible_values"], "enum", &e);
        if !r.used_enums.contains(&e) {
            r.unread.add("enum used by no slot", e);
        }
    }
    let types: Vec<(String, Mapping)> = r.types.clone();
    for (t, def) in &types {
        r.unknown_keys(def, TYPE_KEYS, "type", t);
    }

    let mut warnings = Vec::new();
    let relation_types =
        super::load::merge_relations_by_name(&entity_types, raw_relations, &mut warnings, SOURCE);
    let mut out = r.unread.warnings();
    out.extend(warnings);
    for w in &out {
        tracing::info!(warning = %w, "linkml schema: rule not read");
    }
    tracing::info!(
        entity_types = entity_types.len(),
        relation_types = relation_types.len(),
        constraints = constraints.len(),
        slots = used_slots.len(),
        warnings = out.len(),
        "linkml schema read"
    );
    Ok((
        OntologySchema {
            entity_types,
            relation_types,
            constraints,
            saved_queries: Vec::new(),
        },
        out,
    ))
}

/// Slot keys a role slot of a relationship class has a place for.
const ROLE_SLOT_KEYS: &[&str] = &[
    "name",
    "range",
    "required",
    "multivalued",
    "relational_role",
    "minimum_cardinality",
    "maximum_cardinality",
    "exact_cardinality",
    "domain",
    "is_a",
    "mixins",
];
/// Slot keys a value slot of a relationship class (a relation property) has a place for.
const RELATION_PROPERTY_KEYS: &[&str] = &[
    "name",
    "range",
    "required",
    "description",
    "unit",
    "aliases",
    "domain",
    "is_a",
    "mixins",
];

/// A `represents_relationship` class as a relation type: role slots are roles, value
/// slots properties. `None` (and a warning) when it has fewer than two role slots: the
/// class is then read as an entity type.
fn relationship(
    r: &mut Reader,
    cname: &str,
    c: &Mapping,
    used_slots: &mut HashSet<String>,
) -> Option<RelationTypeDef> {
    let slots = r.class_slots(cname, &mut Vec::new());
    let role_slots = slots
        .iter()
        .filter(|(_, d)| d.contains_key("relational_role"))
        .count();
    if role_slots < 2 {
        r.unread.add(
            "relationship class with fewer than two `relational_role` slots (read as a class)",
            cname,
        );
        return None;
    }
    let mut roles: Vec<(u8, RoleDef)> = Vec::new();
    let mut properties = std::collections::BTreeMap::new();
    for (sname, def) in slots {
        used_slots.insert(sname.clone());
        let at = format!("{cname}.{sname}");
        let role_kind = str_at(&def, "relational_role");
        match (r.range_of(&def, &at), role_kind) {
            (Range::Class(ty), Some(kind)) => {
                for k in keys_of(&def) {
                    if !ROLE_SLOT_KEYS.contains(&k.as_str()) {
                        r.unread.add(format!("role slot `{k}`"), at.clone());
                    }
                }
                let exact = def.get("exact_cardinality").and_then(Y::as_u64);
                let min = def.get("minimum_cardinality").and_then(Y::as_u64).or(exact);
                let max = def.get("maximum_cardinality").and_then(Y::as_u64).or(exact);
                let order = match kind.to_ascii_uppercase().as_str() {
                    "SUBJECT" => 0,
                    "OBJECT" => 1,
                    _ => 2,
                };
                roles.push((
                    order,
                    RoleDef {
                        name: sname,
                        role_type: ty,
                        required: bool_at(&def, "required") || min.is_some_and(|m| m > 0),
                        multivalued: bool_at(&def, "multivalued"),
                        min,
                        max,
                    },
                ));
            }
            (_, Some(_)) => r
                .unread
                .add("`relational_role` on a slot whose range is no class", at),
            (Range::Class(ty), None) => r.unread.add(
                "slot of a relationship class with a class range and no `relational_role`",
                format!("{at}: {ty}"),
            ),
            (range, None) => {
                for k in keys_of(&def) {
                    if !RELATION_PROPERTY_KEYS.contains(&k.as_str()) {
                        r.unread
                            .add(format!("`{k}` on a relationship property"), at.clone());
                    }
                }
                let (prop_type, enum_values) = match range {
                    Range::Enum(e) => ("string".to_string(), Some(r.enum_values(&e))),
                    Range::Value(t) => (t.to_string(), None),
                    Range::Class(_) => unreachable!(),
                };
                let unit = match def.get("unit") {
                    Some(Y::Mapping(u)) => ["ucum_code", "symbol", "iri", "descriptive_name"]
                        .iter()
                        .find_map(|k| str_at(u, k)),
                    Some(v) => text(v),
                    None => None,
                };
                properties.insert(
                    sname,
                    PropertyDef {
                        prop_type,
                        required: bool_at(&def, "required"),
                        description: str_at(&def, "description"),
                        enum_values,
                        unit,
                        aliases: names_at(&def, "aliases"),
                    },
                );
            }
        }
    }
    // Stable: SUBJECT, OBJECT, then the other roles in slot order.
    roles.sort_by_key(|(o, _)| *o);
    let roles: Vec<RoleDef> = roles.into_iter().map(|(_, role)| role).collect();
    for k in ["abstract", "unique_keys", "disjoint_with", "mixins"] {
        if c.contains_key(k) {
            r.unread
                .add(format!("`{k}` on a relationship class"), cname);
        }
    }
    let subclass_of = str_at(c, "is_a").filter(|p| {
        let ok = r.is_relationship(p);
        if !ok {
            r.unread.add(
                "`is_a` of a relationship class on a class that is no relationship",
                format!("{cname}: {p}"),
            );
        }
        ok
    });
    let binary = roles.len() == 2;
    if binary {
        // Each fact of a binary relation has one entity at each end: more is not held.
        for role in roles.iter().filter(|r| {
            r.multivalued || r.min.is_some_and(|m| m > 1) || r.max.is_some_and(|m| m > 1)
        }) {
            r.unread.add(
                "several entities in one role of a binary relationship (read as one)",
                format!("{cname}.{}", role.name),
            );
        }
    }
    tracing::info!(
        class = cname,
        roles = roles.len(),
        properties = properties.len(),
        binary,
        "linkml relationship class read as a relation type"
    );
    Some(RelationTypeDef {
        aliases: Vec::new(),
        name: cname.to_string(),
        description: str_at(c, "description"),
        source: roles[0].role_type.clone(),
        target: roles[1].role_type.clone(),
        roles: if binary { Vec::new() } else { roles },
        properties,
        cardinality: None,
        label: None,
        iri: str_at(c, "class_uri").map(|u| r.expand(&u)),
        iri_source: c.contains_key("class_uri").then_some(IriSource::User),
        same_as: names_at(c, "exact_mappings")
            .iter()
            .map(|m| r.expand(m))
            .collect(),
        subclass_of,
        disjoint_with: Vec::new(),
        key_columns: Vec::new(),
        key_name: None,
        separator: None,
    })
}

/// `prefixes`: `{p: iri}` or `{p: {prefix_prefix, prefix_reference}}`.
fn entries_or_text(v: Option<&Y>) -> Vec<(String, String)> {
    let Some(Y::Mapping(m)) = v else {
        return Vec::new();
    };
    m.iter()
        .filter_map(|(k, v)| {
            let iri = match v {
                Y::Mapping(b) => str_at(b, "prefix_reference")?,
                other => text(other)?,
            };
            Some((text(k)?, iri))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_linkml_and_not_this_engines_schema() {
        let v: Value = serde_yaml::from_str("id: x\nclasses:\n  A: {}\n").unwrap();
        assert!(looks_like_linkml(&v));
        let v: Value = serde_yaml::from_str("entity_types: []\nclasses: {}\nid: x").unwrap();
        assert!(!looks_like_linkml(&v));
        let v: Value = serde_yaml::from_str("classes:\n  A: {}\n").unwrap();
        assert!(!looks_like_linkml(&v));
    }

    #[test]
    fn mixins_fold_into_their_users_and_slot_usage_refines() {
        let (s, w) = schema_from_linkml_text(
            r#"
id: https://example.org/t
name: t
classes:
  Named:
    mixin: true
    slots: [name]
  Thing:
    mixins: [Named]
    slots: [size]
    slot_usage:
      name: {identifier: true}
slots:
  name: {range: string}
  size: {range: integer, multivalued: true}
"#,
        )
        .unwrap();
        assert_eq!(s.entity_types.len(), 1);
        let t = &s.entity_types[0];
        assert_eq!(t.keys, ["name"]);
        assert!(t.properties["name"].required);
        assert_eq!(t.properties["size"].prop_type, "integer");
        assert_eq!(
            w,
            ["LinkML schema: `multivalued` on a value slot (read as one value) not read (1): Thing.size"]
        );
    }
}
