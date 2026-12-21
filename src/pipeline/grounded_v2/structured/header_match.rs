//! One set of rules that matches table headers to a schema without a model, shared by the
//! record-table reader ([`crate::pipeline::schema_driven`]) and the header mapping of the
//! grounded table route ([`super::deterministic_mapping`]), so the two never disagree.
//!
//! Rules, strongest first; a weaker rule only fills a column the stronger ones left open:
//!
//! 1. **Exact**: the header, folded (case, spacing and punctuation dropped, a bracketed unit
//!    dropped), is a property or key name, `<type><property>`, or one of the property's
//!    `aliases`.
//! 2. **Types and relations**: the header names an entity type or synonym (`Company`,
//!    `company_name`), the object of a relation from the row type (`Employer` ->
//!    `EMPLOYED_BY` -> `Company`), or one of a relation's `aliases` (`boss` ->
//!    `REPORTS_TO`).
//! 3. **Tokens**: the header split into words (spaces, `_`, `-`, camelCase; brackets
//!    dropped), less generic modifiers (`full`, `job`, `employee`, `primary`, ...) and the
//!    row type's own names, is the property's name or stem (`Full Name` -> `name`,
//!    `Job Title` -> `title`, `E-mail` -> `email`, `Start Date` -> `started`), here or
//!    through a small built-in multilingual dictionary (`이름`, `氏名`, `nombre` -> `name`).
//! 4. **Value shape** only breaks ties: a `Date` header goes to the one date property when
//!    its cells read as dates, a `Contact` header to the one email property when its cells
//!    hold `@`. Two candidates left means no match: nothing is guessed.
//! 5. **Other types' columns**: a header that begins with another type's name or a
//!    three- or four-letter abbreviation of it (`dept`, `dept_location`) is that type's
//!    entity or property; a prefix two types share stays open.
//! 6. **Values**: a column still open whose filled cells are mostly names of entities the
//!    table makes (`manager`) is the one relation that can link them; two stay open.
//!
//! The row type is the type the plain headers describe ([`row_type`]): a column behind a
//! type's name (`department_name`) says that type is referenced, not the row. A column that
//! holds another type's key (`sku`) references that type too, and a table of such columns
//! with no row type of its own is a junction table, one relation per row ([`junction`]).
//!
//! No model call, no outside word list: the dictionary below is this crate's own.

use std::collections::HashSet;

pub mod junction;

use super::Cell;
use crate::ir::temporal;
use crate::schema::{EntityTypeDef, OntologySchema, PropertyDef};

/// What a header names in the schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderRole {
    /// The name of an entity of this type.
    Name(String),
    /// A declared property (or key) of this type, not `name`.
    Prop(String, String),
    /// An entity of a type other than the row type, linked to the row entity by `rel`
    /// (the row entity is the source when the flag is true).
    Entity {
        ty: String,
        rel: Option<(String, bool)>,
    },
}

/// How a table's headers map to the schema.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TablePlan {
    /// The entity type one row describes: the type whose properties at least two headers
    /// name.
    pub row_type: Option<String>,
    /// Each column's role, `None` where no rule matched.
    pub columns: Vec<Option<HeaderRole>>,
    /// Columns left open because more than one property fits them equally, with those
    /// properties (`Date` with two date properties).
    pub ambiguous: Vec<(usize, Vec<String>)>,
    /// Second roles: a property of the row type that is also another type's key
    /// (`order_id` of an order line keyed by `order_id, line_no`) or linked entity
    /// column (`language` or `organization` on an induced row type) references that type.
    pub references: Vec<(usize, HeaderRole)>,
    /// The table has no row type and its rows are relations. Its end columns are
    /// [`HeaderRole::Entity`] without a relation.
    pub junction: Option<junction::Junction>,
    /// Columns that reference a type several relations join to the row type, with none
    /// picked.
    pub undecided: Vec<junction::Undecided>,
}

impl TablePlan {
    /// Warnings for the columns `unmatched` names (indices into `headers`): the column
    /// name only, never a cell.
    pub fn warnings(&self, headers: &[String], unmatched: &[usize]) -> Vec<String> {
        unmatched
            .iter()
            .filter_map(|&i| {
                let h = headers.get(i)?.trim();
                if h.is_empty() {
                    return None;
                }
                Some(match self.ambiguous.iter().find(|(c, _)| *c == i) {
                    Some((_, props)) if props.len() > 1 => format!(
                        "column \"{h}\" matches nothing in the schema (it fits {} equally, so it was left out)",
                        and_list(props)
                    ),
                    Some((_, props)) => format!(
                        "column \"{h}\" matches nothing in the schema (another column fits {} too, so both were left out)",
                        and_list(props)
                    ),
                    None => unmatched_warning(h),
                })
            })
            .collect()
    }
}

/// The warning for column `h` when no type or relation of the schema takes it.
pub fn unmatched_warning(h: &str) -> String {
    format!("column \"{}\" matches nothing in the schema", h.trim())
}

/// `a`, `a and b`, `a, b and c`.
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// Case, spacing and punctuation folded away: `Start-Date` -> `startdate`.
pub fn fold(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Header without a bracketed unit: `Price (USD)` -> `Price`, `Weight [kg]` -> `Weight`.
pub fn strip_unit(h: &str) -> &str {
    let t = h.trim();
    match t.find(['(', '[']) {
        Some(i) if i > 0 && t.ends_with([')', ']']) => t[..i].trim(),
        _ => t,
    }
}

/// A header's words, lower case: split at spaces, `_`, `-`, `.`, `/` and camelCase
/// humps, with bracketed parts dropped (`startDate (UTC)` -> `start`, `date`).
pub fn tokens(h: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut prev: Option<char> = None;
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            out.push(cur.to_lowercase());
            cur.clear();
        }
    };
    for c in h.chars() {
        match c {
            '(' | '[' | '{' => {
                flush(&mut cur, &mut out);
                depth += 1;
            }
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            c if c.is_alphanumeric() => {
                let hump = c.is_uppercase()
                    && prev.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit());
                if hump {
                    flush(&mut cur, &mut out);
                }
                cur.push(c);
            }
            _ => flush(&mut cur, &mut out),
        }
        prev = Some(c);
    }
    flush(&mut cur, &mut out);
    out
}

/// Words that qualify a header without naming what it holds (`Full Name`, `Job Title`,
/// `Employee Name`, `Primary Email`).
const GENERIC: &[&str] = &[
    "full",
    "job",
    "employee",
    "employees",
    "staff",
    "member",
    "user",
    "person",
    "people",
    "customer",
    "client",
    "contact",
    "primary",
    "main",
    "first",
    "preferred",
    "official",
    "current",
    "display",
    "legal",
    "work",
    "business",
    "personal",
    "mobile",
    "cell",
    "e",
    "직원",
    "사원",
    "담당자",
    "고객",
];

/// Words that make `name` only part of a name: `First Name` is not the full name.
const NAME_PARTS: &[&str] = &[
    "first", "given", "last", "middle", "family", "sur", "nick", "maiden",
];

/// Words that only say a column holds a date (`Start Date` -> `start`).
const DATE_WORDS: &[&str] = &["date", "day", "on", "at", "dt"];

/// Built-in multilingual header dictionary: each group is one concept, every spelling
/// folded. The first entry is the concept's key.
const CONCEPTS: &[&[&str]] = &[
    &[
        "name", "fullname", "이름", "성명", "성함", "氏名", "名前", "姓名", "名称", "nombre",
        "nom", "nome",
    ],
    &[
        "email",
        "mail",
        "emailaddress",
        "mailaddress",
        "이메일",
        "메일",
        "전자메일",
        "이메일주소",
        "メール",
        "メールアドレス",
        "邮箱",
        "电子邮件",
        "correo",
        "correoelectronico",
        "courriel",
    ],
    &[
        "title", "jobtitle", "position", "직함", "직위", "직책", "役職", "职位", "职务", "cargo",
        "puesto", "titre", "poste",
    ],
    &[
        "phone",
        "telephone",
        "tel",
        "phonenumber",
        "전화",
        "전화번호",
        "휴대폰",
        "電話",
        "電話番号",
        "电话",
        "teléfono",
        "telefono",
        "téléphone",
    ],
    &[
        "address",
        "addr",
        "주소",
        "住所",
        "地址",
        "dirección",
        "direccion",
        "adresse",
    ],
    &[
        "organization",
        "organisation",
        "org",
        "company",
        "firm",
        "institution",
        "agency",
        "회사",
        "회사명",
        "기관",
        "기관명",
        "소속",
        "会社",
        "公司",
        "empresa",
        "entreprise",
    ],
    &["city", "도시", "市", "ciudad", "ville"],
    &["country", "국가", "나라", "国", "país", "pais", "pays"],
    &["date", "날짜", "일자", "日付", "日期", "fecha"],
    &["contact", "연락처", "連絡先", "联系方式", "contacto"],
];

/// The concept key of a folded word, or the word itself.
fn canon(w: &str) -> &str {
    CONCEPTS
        .iter()
        .find(|g| g.contains(&w))
        .map(|g| g[0])
        .unwrap_or(w)
}

/// `started` -> `start`, `titles` -> `title`: a folded word without one `-ed`, `-ing` or
/// `-s` ending, when at least three letters stay.
fn stem(w: &str) -> &str {
    for suf in ["ing", "ed", "s"] {
        if let Some(s) = w.strip_suffix(suf) {
            if s.chars().count() >= 3 {
                return s;
            }
        }
    }
    w
}

fn is_temporal(p: &PropertyDef) -> bool {
    matches!(p.prop_type.to_lowercase().as_str(), "date" | "datetime")
}

fn type_names(et: &EntityTypeDef) -> Vec<String> {
    std::iter::once(fold(&et.name))
        .chain(et.synonyms.iter().map(|s| fold(s)))
        .filter(|n| !n.is_empty())
        .collect()
}

/// The declared property (or key) of `et` that header `h` names exactly: its name,
/// `<type><name>`, or one of its `aliases`, after folding (rule 1).
pub fn exact_prop(et: &EntityTypeDef, h: &str) -> Option<String> {
    exact_prop_how(et, h).map(|(p, _)| p)
}

/// [`exact_prop`], and whether the header reached the property only through the type's
/// name before it (`department_name` for `Department.name`).
fn exact_prop_how(et: &EntityTypeDef, h: &str) -> Option<(String, bool)> {
    let f = fold(strip_unit(h));
    let full = fold(h);
    if f.is_empty() && full.is_empty() {
        return None;
    }
    let tf = fold(&et.name);
    let hit = |n: &str| !n.is_empty() && (n == f || n == full);
    let props = || et.properties.keys().chain(et.keys.iter());
    if let Some(p) = props().find(|p| hit(&fold(p))) {
        return Some((p.clone(), false));
    }
    if let Some((p, _)) = et
        .properties
        .iter()
        .find(|(_, d)| d.aliases.iter().any(|a| hit(&fold(a))))
    {
        return Some((p.clone(), false));
    }
    props()
        .find(|p| hit(&format!("{tf}{}", fold(p))))
        .map(|p| (p.clone(), true))
}

/// What a header's leading words say of an entity type: they spell its name or synonym
/// (`department_location`, `order_item_id`), or, as one word, abbreviate it
/// ([`abbreviates`]: `dept_location`, `cust`). `rest` is the folded remainder.
#[derive(Debug, Clone)]
struct TypePrefix<'a> {
    et: &'a EntityTypeDef,
    rest: String,
}

/// The types header `h` begins with (see [`TypePrefix`]): those it spells out, else
/// those its first word abbreviates. No outside word list: only the schema's own names.
fn type_prefixes<'a>(schema: &'a OntologySchema, h: &str) -> Vec<TypePrefix<'a>> {
    let toks = tokens(h);
    if toks.is_empty() {
        return Vec::new();
    }
    let mut spelled: Vec<TypePrefix<'a>> = Vec::new();
    let mut abbreviated: Vec<TypePrefix<'a>> = Vec::new();
    for et in &schema.entity_types {
        let names = type_names(et);
        let spelt = (1..=toks.len()).find(|&k| names.contains(&toks[..k].concat()));
        if let Some(k) = spelt {
            spelled.push(TypePrefix {
                et,
                rest: toks[k..].concat(),
            });
            continue;
        }
        // A whole word of the type's name is no abbreviation (`action` of ActionItem).
        let words: Vec<String> = std::iter::once(&et.name)
            .chain(&et.synonyms)
            .flat_map(|n| tokens(n))
            .collect();
        if !words.contains(&toks[0]) && names.iter().any(|n| abbreviates(&toks[0], n)) {
            abbreviated.push(TypePrefix {
                et,
                rest: toks[1..].concat(),
            });
        }
    }
    if spelled.is_empty() {
        abbreviated
    } else {
        spelled
    }
}

/// True when word `a` abbreviates type name `n`: three or four letters, the first three
/// beginning `n` and any fourth following later in it (`org`, `cust`, `dept` for
/// `department`; not `de`, `date`, `depart` or `department`).
fn abbreviates(a: &str, n: &str) -> bool {
    let a: Vec<char> = a.chars().collect();
    let n: Vec<char> = n.chars().collect();
    if !(3..=4).contains(&a.len()) || a.len() >= n.len() || a[..3] != n[..3] {
        return false;
    }
    let mut rest = n[3..].iter();
    a[3..].iter().all(|c| rest.any(|m| m == c))
}

/// Folded remainders that make a prefixed header the entity's own name (`dept`,
/// `dept_name`, `dept_id`, `dept_title`).
fn names_entity(et: &EntityTypeDef, rest: &str) -> bool {
    rest.is_empty()
        || matches!(rest, "name" | "id" | "title")
        || exact_prop(et, rest).is_some_and(|p| p == "name")
}

/// The property of `p.et` a prefixed header names by its remainder (`location` of
/// `dept_location`), `name` for the entity's own name, `None` when it names neither.
fn prefixed_prop(p: &TypePrefix) -> Option<String> {
    if names_entity(p.et, &p.rest) {
        return Some("name".into());
    }
    exact_prop(p.et, &p.rest)
}

/// True when a relation name (folded, e.g. `ownedby`, `withsupplier`, `signedby`)
/// matches a column header base (e.g. `owner`, `supplier`, `signer`).
fn rel_matches_header(rel_folded: &str, base: &str) -> bool {
    if base.is_empty() {
        return false;
    }
    if rel_folded.contains(base) {
        return true;
    }
    if let Some(stem) = base
        .strip_suffix("er")
        .or_else(|| base.strip_suffix("or"))
        .filter(|s| s.chars().count() >= 3)
    {
        return rel_folded.starts_with(stem) || rel_folded.contains(&format!("{stem}ed"));
    }
    false
}

/// A folded column header without a trailing `name` or `id` (`suppliername` -> `supplier`).
pub fn strip_name_id_suffix(f: &str) -> &str {
    f.strip_suffix("name")
        .or_else(|| f.strip_suffix("id"))
        .filter(|s| s.chars().count() >= 3)
        .unwrap_or(f)
}

/// The relation linking `row_ty` and `ty` for a column whose folded header is `f`: the one
/// relation between them, or the one the header names among several.
fn link(schema: &OntologySchema, row_ty: &str, ty: &str, f: &str) -> Option<(String, bool)> {
    let base = strip_name_id_suffix(f);
    let cands: Vec<(String, bool)> = schema
        .relation_types
        .iter()
        .filter_map(|r| {
            if (r.source == row_ty || r.source == "*") && r.target == ty {
                Some((r.name.clone(), true))
            } else if r.source == ty && (r.target == row_ty || r.target == "*") {
                Some((r.name.clone(), false))
            } else {
                None
            }
        })
        .collect();
    match cands.len() {
        0 => None,
        1 => cands.into_iter().next(),
        _ => cands.into_iter().find(|(r, _)| {
            let rf = fold(r);
            rel_matches_header(&rf, f) || rel_matches_header(&rf, base)
        }),
    }
}

/// The entity type other than `row_ty` that header `h` names (`company`, `company_name`,
/// `supplier` for `WITH_SUPPLIER`), and how it links to the row type (rule 2).
pub fn entity_col(schema: &OntologySchema, row_ty: &str, h: &str) -> Option<HeaderRole> {
    let f = fold(strip_unit(h));
    let named = schema.entity_types.iter().find(|et| {
        et.name != row_ty
            && type_names(et).iter().any(|n| {
                *n == f
                    || format!("{n}name") == f
                    || format!("{n}id") == f
                    || format!("{n}title") == f
            })
    });
    if let Some(et) = named {
        return Some(HeaderRole::Entity {
            ty: et.name.clone(),
            rel: link(schema, row_ty, &et.name, &f),
        });
    }
    let base = strip_name_id_suffix(&f);
    // A relation whose `aliases` name the column (`manager`, `boss` for REPORTS_TO).
    let aliased: Vec<(String, String, bool)> = schema
        .relation_types
        .iter()
        .filter(|r| {
            r.aliases.iter().any(|a| {
                let a = fold(a);
                !a.is_empty() && (a == f || a == base)
            })
        })
        .filter_map(|r| {
            if r.source == row_ty && r.target != "*" {
                Some((r.target.clone(), r.name.clone(), true))
            } else if r.target == row_ty && r.source != "*" {
                Some((r.source.clone(), r.name.clone(), false))
            } else {
                None
            }
        })
        .collect();
    if let [(ty, rel, row_is_source)] = aliased.as_slice() {
        return Some(HeaderRole::Entity {
            ty: ty.clone(),
            rel: Some((rel.clone(), *row_is_source)),
        });
    }
    // The key of one other type (`sku` for a Product keyed by `sku`), when a relation joins
    // that type to the row.
    if let Some(et) = junction::key_type(schema, h).filter(|et| et.name != row_ty) {
        let rel = key_link(schema, row_ty, &et.name, &f);
        if !matches!(&rel, Err(fits) if fits.is_empty()) {
            return Some(HeaderRole::Entity {
                ty: et.name.clone(),
                rel: rel.ok(),
            });
        }
    }
    // A relation from or to the row type named after the column:
    // `supplier` / `supplier_name` -> WITH_SUPPLIER, `owner` -> OWNED_BY, `signer` -> SIGNED_BY.
    if base.chars().count() >= 4 {
        let hits: Vec<(String, String, bool)> = schema
            .relation_types
            .iter()
            .filter_map(|r| {
                if !rel_matches_header(&fold(&r.name), base) {
                    return None;
                }
                if r.source == row_ty && r.target != "*" {
                    Some((r.target.clone(), r.name.clone(), true))
                } else if r.target == row_ty && r.source != "*" {
                    Some((r.source.clone(), r.name.clone(), false))
                } else {
                    None
                }
            })
            .collect();
        if hits.len() == 1 {
            let (ty, rel, row_is_source) = hits.into_iter().next().unwrap();
            return Some(HeaderRole::Entity {
                ty,
                rel: Some((rel, row_is_source)),
            });
        }
    }
    None
}

/// The columns that hold the properties of relation `rel` (its own and inherited ones), by
/// name or alias, less the `taken` ones.
pub fn relation_prop_columns(
    schema: &OntologySchema,
    rel: &str,
    headers: &[String],
    taken: &[usize],
) -> Vec<(String, usize)> {
    let folded: Vec<(String, String)> = headers
        .iter()
        .map(|h| (fold(h), fold(strip_unit(h))))
        .collect();
    schema
        .relation_properties(rel)
        .iter()
        .filter_map(|(name, def)| {
            let wanted: Vec<String> = std::iter::once(name)
                .chain(&def.aliases)
                .map(|n| fold(n))
                .filter(|n| !n.is_empty())
                .collect();
            let col = folded
                .iter()
                .enumerate()
                .filter(|(c, _)| !taken.contains(c))
                .find(|(_, (full, bare))| wanted.contains(full) || wanted.contains(bare))?
                .0;
            Some((name.clone(), col))
        })
        .collect()
}

/// [`link`] for a key column of type `ty`, through the parents of both types too, and the
/// relations that fit when none is picked.
fn key_link(
    schema: &OntologySchema,
    row_ty: &str,
    ty: &str,
    f: &str,
) -> std::result::Result<(String, bool), Vec<String>> {
    if let Some(l) = link(schema, row_ty, ty, f) {
        return Ok(l);
    }
    let mut cands = junction::joining(schema, row_ty, ty);
    if cands.len() == 1 {
        return Ok(cands.remove(0));
    }
    let mut names: Vec<String> = cands.into_iter().map(|(r, _)| r).collect();
    names.sort();
    names.dedup();
    Err(names)
}

/// The header's words less generic modifiers and `own` (the row type's names), unless
/// one of them names another entity type. Empty when nothing is left.
fn rest_words(h: &str, own: &[String], others: &HashSet<String>) -> Vec<String> {
    tokens(h)
        .into_iter()
        .filter(|w| others.contains(w) || !(GENERIC.contains(&w.as_str()) || own.contains(w)))
        .collect()
}

/// The folded forms a header may name a property by: what is left after modifiers
/// (`Full Name` -> `name`), and that less a trailing date word when `temporal`
/// (`Start Date` -> `start`).
fn header_forms(h: &str, own: &[String], others: &HashSet<String>, temporal: bool) -> Vec<String> {
    let all = tokens(h);
    let rest = rest_words(h, own, others);
    // `First Name`, `Last Name`: part of a name is not the name.
    if rest.len() == 1
        && canon(&rest[0]) == "name"
        && all.iter().any(|w| NAME_PARTS.contains(&w.as_str()))
    {
        return Vec::new();
    }
    let mut forms: Vec<String> = Vec::new();
    let mut push = |f: String| {
        if !f.is_empty() && !forms.contains(&f) {
            forms.push(f);
        }
    };
    push(rest.concat());
    if temporal && rest.len() > 1 && DATE_WORDS.contains(&rest[rest.len() - 1].as_str()) {
        push(rest[..rest.len() - 1].concat());
    }
    forms
}

/// The folded forms a property answers to: its name, its stem, its concept, and the same
/// for each word-trimmed variant (`start_date` -> `start` for a date).
fn prop_forms(name: &str, def: Option<&PropertyDef>) -> Vec<String> {
    let mut forms = vec![fold(name)];
    if def.is_some_and(is_temporal) {
        let words = tokens(name);
        if words.len() > 1 && DATE_WORDS.contains(&words[words.len() - 1].as_str()) {
            forms.push(words[..words.len() - 1].concat());
        }
    }
    if let Some(d) = def {
        forms.extend(d.aliases.iter().map(|a| fold(a)));
    }
    forms.retain(|f| !f.is_empty());
    forms
}

/// True when two folded forms name the same thing: equal, the same stem, or the same
/// dictionary concept.
fn same(a: &str, b: &str) -> bool {
    a == b || stem(a) == stem(b) || canon(a) == canon(b)
}

/// The properties (or keys) of `et` that header `h` names by its words (rule 3), with
/// `own` the row type's names stripped as modifiers.
fn token_props(
    et: &EntityTypeDef,
    h: &str,
    own: &[String],
    others: &HashSet<String>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in et.properties.keys().chain(et.keys.iter()) {
        if out.contains(p) {
            continue;
        }
        let def = et.properties.get(p);
        let hf = header_forms(h, own, others, def.is_some_and(is_temporal));
        let pf = prop_forms(p, def);
        if hf.iter().any(|a| pf.iter().any(|b| same(a, b))) {
            out.push(p.clone());
        }
    }
    out
}

/// What the cells of one column look like.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Shape {
    dates: bool,
    emails: bool,
}

fn shape(rows: &[Vec<Option<Cell>>], col: usize) -> Shape {
    let values: Vec<&str> = rows
        .iter()
        .take(50)
        .filter_map(|r| r.get(col)?.as_ref())
        .map(|c| c.value.trim())
        .filter(|v| !v.is_empty())
        .collect();
    if values.is_empty() {
        return Shape::default();
    }
    let order = temporal::infer_day_month_order(values.iter().copied());
    let dated = values
        .iter()
        .filter(|v| {
            v.chars().any(|c| !c.is_ascii_digit()) && temporal::parse_datetime(v, order).is_some()
        })
        .count();
    let mailed = values
        .iter()
        .filter(|v| {
            v.split_once('@')
                .is_some_and(|(a, b)| !a.is_empty() && b.contains('.'))
        })
        .count();
    Shape {
        dates: dated * 10 >= values.len() * 8,
        emails: mailed * 10 >= values.len() * 8,
    }
}

/// The candidates a kind-only header stands for (`Date` -> every date property,
/// `Contact` -> every email or phone property) among `props`.
fn kind_candidates(
    et: &EntityTypeDef,
    h: &str,
    own: &[String],
    others: &HashSet<String>,
) -> Vec<String> {
    let rest: String = {
        let r = rest_words(h, own, others);
        if r.is_empty() {
            tokens(h).concat()
        } else {
            r.concat()
        }
    };
    match canon(&rest) {
        "date" => et
            .properties
            .iter()
            .filter(|(_, d)| is_temporal(d))
            .map(|(p, _)| p.clone())
            .collect(),
        "contact" => et
            .properties
            .keys()
            .filter(|p| matches!(canon(&fold(p)), "email" | "phone"))
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

/// Keeps the candidates the column's cells fit: date properties for dates, email
/// properties for addresses with `@`.
fn by_shape(et: &EntityTypeDef, cands: Vec<String>, s: Shape) -> Vec<String> {
    if s.dates {
        let t: Vec<String> = cands
            .iter()
            .filter(|p| et.properties.get(*p).is_some_and(is_temporal))
            .cloned()
            .collect();
        if !t.is_empty() {
            return t;
        }
    }
    if s.emails {
        let e: Vec<String> = cands
            .iter()
            .filter(|p| canon(&fold(p)) == "email")
            .cloned()
            .collect();
        if !e.is_empty() {
            return e;
        }
    }
    cands
}

/// What the loose rules (3 and 4) make of column `col` against `et`: a property, or the
/// candidates that tie.
enum Loose {
    One(String),
    Tie(Vec<String>),
    None,
}

fn loose_prop(
    et: &EntityTypeDef,
    h: &str,
    rows: &[Vec<Option<Cell>>],
    col: usize,
    claimed: &HashSet<String>,
    others: &HashSet<String>,
) -> Loose {
    let own = type_names(et);
    let free = |v: Vec<String>| -> Vec<String> {
        v.into_iter().filter(|p| !claimed.contains(p)).collect()
    };
    let named = free(token_props(et, h, &own, others));
    let (cands, needs_shape) = if named.is_empty() {
        (free(kind_candidates(et, h, &own, others)), true)
    } else {
        (named, false)
    };
    if cands.is_empty() {
        return Loose::None;
    }
    let s = if rows.is_empty() {
        Shape::default()
    } else {
        shape(rows, col)
    };
    // A kind-only header (`Date`) is taken only when its cells show that kind.
    if needs_shape && !(s.dates || s.emails) {
        return if cands.len() > 1 {
            Loose::Tie(cands)
        } else {
            Loose::None
        };
    }
    let cands = if cands.len() > 1 || needs_shape {
        by_shape(et, cands, s)
    } else {
        cands
    };
    match cands.len() {
        1 => {
            let p = cands.into_iter().next().unwrap();
            let fits = !needs_shape
                || (s.dates && et.properties.get(&p).is_some_and(is_temporal))
                || (s.emails && canon(&fold(&p)) == "email");
            if fits {
                Loose::One(p)
            } else {
                Loose::None
            }
        }
        _ => Loose::Tie(cands),
    }
}

/// The entity type a header names through the dictionary or its words (`Organization`
/// for a `Company` type, `Employer Name` stripped of `name`), other than `row_ty`.
fn loose_type(schema: &OntologySchema, row_ty: Option<&str>, h: &str) -> Option<String> {
    let all_types = other_names(schema, None);
    let words: Vec<String> = tokens(h)
        .into_iter()
        .filter(|w| all_types.contains(w) || !GENERIC.contains(&w.as_str()))
        .collect();
    let mut forms = vec![words.concat()];
    if words.len() > 1 && matches!(words[words.len() - 1].as_str(), "name" | "id") {
        forms.push(words[..words.len() - 1].concat());
    }
    let hits: Vec<&EntityTypeDef> = schema
        .entity_types
        .iter()
        .filter(|et| Some(et.name.as_str()) != row_ty)
        .filter(|et| {
            type_names(et)
                .iter()
                .any(|n| forms.iter().any(|f| !f.is_empty() && canon(f) == canon(n)))
        })
        .collect();
    (hits.len() == 1).then(|| hits[0].name.clone())
}

/// What a table's headers say for `et` as its row type.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Support {
    /// Distinct properties (or keys) plain headers name: `email`, `name`, the type's own
    /// name as a header (`employee`).
    plain: usize,
    /// Distinct other properties headers name only with the type before them
    /// (`department_location`, `dept_location`): evidence the type is referenced.
    prefixed: usize,
    /// A plain header names the type's `name` or a key (`order_id`).
    anchored: bool,
}

impl Support {
    fn distinct(&self) -> usize {
        self.plain + self.prefixed
    }

    /// Plain headers count twice what prefixed ones do.
    fn score(&self) -> usize {
        2 * self.plain + self.prefixed
    }
}

/// The distinct properties or keys of `et` the headers name, plain or behind the type's
/// name (rule 1, and with `loose` rule 3 where it gives one property). A property a
/// prefixed header names (`department_name`) is not counted plain for a bare header too
/// (`name`): the bare one belongs to the row, which is then another type.
fn support(
    schema: &OntologySchema,
    et: &EntityTypeDef,
    headers: &[String],
    others: &HashSet<String>,
    loose: bool,
) -> Support {
    let own = type_names(et);
    let mut plain: HashSet<String> = HashSet::new();
    let mut prefixed: HashSet<String> = HashSet::new();
    let mut anchors: HashSet<String> = HashSet::new();
    for h in headers {
        if own.contains(&fold(strip_unit(h))) {
            continue;
        }
        match exact_prop_how(et, h) {
            Some((p, false)) => {
                anchors.insert(p.clone());
                plain.insert(p);
                continue;
            }
            Some((p, true)) => {
                prefixed.insert(p);
                continue;
            }
            None => {}
        }
        let prefixes = type_prefixes(schema, h);
        if let [tp] = prefixes.as_slice() {
            if tp.et.name == et.name {
                if let Some(p) = prefixed_prop(tp) {
                    prefixed.insert(p);
                }
            }
            continue;
        }
        if loose && prefixes.is_empty() {
            if let [p] = token_props(et, h, &own, others).as_slice() {
                plain.insert(p.clone());
            }
        }
    }
    plain.retain(|p| !prefixed.contains(p));
    let anchored = anchors
        .iter()
        .any(|p| plain.contains(p) && (p == "name" || et.keys.contains(p)));
    Support {
        plain: plain.len(),
        prefixed: prefixed.len(),
        anchored,
    }
}

/// Folded names and synonyms of every entity type except `ty`.
fn other_names(schema: &OntologySchema, ty: Option<&str>) -> HashSet<String> {
    schema
        .entity_types
        .iter()
        .filter(|e| Some(e.name.as_str()) != ty)
        .flat_map(type_names)
        .collect()
}

/// The row type of a table, by the exact rules (rule 1) and, failing them, by any rule:
///
/// * A candidate has at least two distinct properties named, or is the one type a plain
///   header anchors by its name or a key (`order_id`) in a table whose other columns
///   name other types (`customer_name`, `product_price`).
/// * Candidates named by plain headers beat those named only behind their type's name
///   (`department_name` says Department is referenced, not the row); then the higher
///   score (a plain property counts twice a prefixed one); then an anchor; then the
///   schema's order.
pub fn row_type<'a>(schema: &'a OntologySchema, headers: &[String]) -> Option<&'a EntityTypeDef> {
    // A header that is none of `et`'s own properties and begins with another type's name
    // (`customer_name` beside `order_id`).
    let refers_elsewhere = |et: &EntityTypeDef| {
        headers.iter().any(|h| {
            exact_prop(et, h).is_none()
                && type_prefixes(schema, h)
                    .iter()
                    .any(|tp| tp.et.name != et.name)
        })
    };
    for loose in [false, true] {
        let scored: Vec<(&EntityTypeDef, Support)> = schema
            .entity_types
            .iter()
            .map(|et| {
                let others = other_names(schema, Some(&et.name));
                (et, support(schema, et, headers, &others, loose))
            })
            .collect();
        let anchored: Vec<&str> = scored
            .iter()
            .filter(|(_, s)| s.anchored)
            .map(|(et, _)| et.name.as_str())
            .collect();
        let mut best: Option<(&EntityTypeDef, Support)> = None;
        for (et, s) in &scored {
            let candidate =
                s.distinct() >= 2 || (s.anchored && anchored.len() == 1 && refers_elsewhere(et));
            if !candidate {
                continue;
            }
            let rank = |s: &Support| (s.plain > 0, s.score(), s.anchored);
            if best.is_none_or(|(_, b)| rank(s) > rank(&b)) {
                best = Some((et, *s));
            }
        }
        if let Some((et, _)) = best {
            tracing::debug!(
                row_type = %et.name,
                loose,
                scores = ?scored
                    .iter()
                    .map(|(t, s)| format!("{}: plain {} prefixed {} anchored {}", t.name, s.plain, s.prefixed, s.anchored))
                    .collect::<Vec<_>>(),
                "row type chosen by the distinct properties plain and prefixed headers name"
            );
            return Some(et);
        }
    }
    // When every anchored type is anchored on the exact same plain header(s) (such as a
    // shared `name` column after a single `ref:<Entity>` column became a relation type)
    // and only one of those types has an outgoing `entity_col` match on another header,
    // that type is the row (`name, home_branch` -> `Member`, not a junction table).
    let anchor_cols = |et: &EntityTypeDef| -> Vec<usize> {
        let own = type_names(et);
        headers
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                if own.contains(&fold(strip_unit(h))) {
                    return None;
                }
                let (p, false) = exact_prop_how(et, h)? else {
                    return None;
                };
                (p == "name" || et.keys.contains(&p)).then_some(i)
            })
            .collect()
    };
    let anchored_cols: Vec<(&EntityTypeDef, Vec<usize>)> = schema
        .entity_types
        .iter()
        .filter_map(|et| {
            let cols = anchor_cols(et);
            (!cols.is_empty()).then_some((et, cols))
        })
        .collect();
    if let Some((_, first_cols)) = anchored_cols.first() {
        if anchored_cols.iter().all(|(_, cols)| cols == first_cols) {
            let outgoing: Vec<&EntityTypeDef> = anchored_cols
                .iter()
                .map(|(et, _)| *et)
                .filter(|et| {
                    let own = type_names(et);
                    headers.iter().enumerate().any(|(i, h)| {
                        !first_cols.contains(&i)
                            && !own.contains(&fold(strip_unit(h)))
                            && exact_prop(et, h).is_none()
                            && matches!(
                                entity_col(schema, &et.name, h),
                                Some(HeaderRole::Entity {
                                    rel: Some((_, true)),
                                    ..
                                })
                            )
                    })
                })
                .collect();
            if let [et] = outgoing.as_slice() {
                tracing::debug!(
                    row_type = %et.name,
                    "row type chosen by shared anchor and unique outgoing relation header"
                );
                return Some(et);
            }
        }
    }
    None
}

/// What a column behind a type's name or abbreviation is.
enum Prefixed {
    Role(HeaderRole),
    /// It begins more than one type it could belong to: their names.
    Tie(Vec<String>),
    None,
}

/// The role of header `h` that begins with a type's name or abbreviation, `row` being the
/// row type: that type's entity (`dept`, `dept_name`) linked to the row, or one of its
/// properties (`dept_location`). A property of the row type it already has is no match.
fn prefixed_role(
    schema: &OntologySchema,
    row: &EntityTypeDef,
    h: &str,
    claimed: &HashSet<String>,
) -> Prefixed {
    let fits: Vec<(&EntityTypeDef, String)> = type_prefixes(schema, h)
        .iter()
        .filter_map(|tp| Some((tp.et, prefixed_prop(tp)?)))
        .collect();
    match fits.as_slice() {
        [] => Prefixed::None,
        [(et, p)] if et.name == row.name => {
            if claimed.contains(p) {
                Prefixed::None
            } else if p == "name" {
                Prefixed::Role(HeaderRole::Name(row.name.clone()))
            } else {
                Prefixed::Role(HeaderRole::Prop(row.name.clone(), p.clone()))
            }
        }
        [(et, p)] if p == "name" => Prefixed::Role(HeaderRole::Entity {
            ty: et.name.clone(),
            rel: link(schema, &row.name, &et.name, &fold(strip_unit(h))),
        }),
        [(et, p)] => Prefixed::Role(HeaderRole::Prop(et.name.clone(), p.clone())),
        many => {
            let mut names: Vec<String> = many.iter().map(|(et, _)| et.name.clone()).collect();
            names.sort();
            names.dedup();
            Prefixed::Tie(names)
        }
    }
}

/// What the values of an unmatched column make of it.
enum ByValues {
    Role(HeaderRole),
    /// The values name entities more than one relation could link: those relations.
    Tie(Vec<String>),
    None,
}

/// The filled cells of column `col` (the first 10,000 rows), trimmed and lower-cased.
pub fn column_values(rows: &[Vec<Option<Cell>>], col: usize) -> Vec<String> {
    const MAX_ROWS: usize = 10_000;
    rows.iter()
        .take(MAX_ROWS)
        .filter_map(|r| r.get(col)?.as_ref())
        .map(|cell| cell.value.trim().to_lowercase())
        .filter(|v| !v.is_empty())
        .collect()
}

/// True when more than half of `values` (and at least one) are in `names`.
pub fn mostly_in(values: &[String], names: &HashSet<String>) -> bool {
    let hits = values.iter().filter(|v| names.contains(*v)).count();
    hits > 0 && hits * 2 > values.len()
}

/// Column `col`, matched by no header rule, read by its values: when most of its filled
/// cells are names of entities of type T this table makes (the row type's name or key
/// column, or another type's entity column) and exactly one relation links the row type
/// to T or T to it (the row type itself included), it is that relation's other end.
fn by_values(
    schema: &OntologySchema,
    row: &EntityTypeDef,
    columns: &[Option<HeaderRole>],
    rows: &[Vec<Option<Cell>>],
    col: usize,
) -> ByValues {
    let values_of = |c: usize| column_values(rows, c);
    let values = values_of(col);
    if values.is_empty() {
        return ByValues::None;
    }
    // Each type this table makes entities of, with the columns that name them.
    let mut named: Vec<(&str, HashSet<String>)> = Vec::new();
    for (c, role) in columns.iter().enumerate() {
        let ty = match role {
            Some(HeaderRole::Name(t)) if *t == row.name => t.as_str(),
            Some(HeaderRole::Prop(t, p)) if *t == row.name && row.keys.contains(p) => t.as_str(),
            Some(HeaderRole::Entity { ty, .. }) => ty.as_str(),
            _ => continue,
        };
        let vals = values_of(c);
        match named.iter_mut().find(|(t, _)| *t == ty) {
            Some((_, set)) => set.extend(vals),
            None => named.push((ty, vals.into_iter().collect())),
        }
    }
    let mut rels: Vec<(String, String, bool)> = Vec::new();
    for (ty, set) in &named {
        if !mostly_in(&values, set) {
            continue;
        }
        for r in &schema.relation_types {
            if r.source == row.name && r.target == *ty {
                rels.push((ty.to_string(), r.name.clone(), true));
            } else if r.source == *ty && r.target == row.name {
                rels.push((ty.to_string(), r.name.clone(), false));
            }
        }
    }
    match rels.as_slice() {
        [] => ByValues::None,
        [(ty, rel, row_is_source)] => ByValues::Role(HeaderRole::Entity {
            ty: ty.clone(),
            rel: Some((rel.clone(), *row_is_source)),
        }),
        many => {
            let mut names: Vec<String> = many.iter().map(|(_, r, _)| r.clone()).collect();
            names.sort();
            names.dedup();
            if names.len() == 1 {
                let (ty, rel, row_is_source) = many[0].clone();
                return ByValues::Role(HeaderRole::Entity {
                    ty,
                    rel: Some((rel, row_is_source)),
                });
            }
            ByValues::Tie(names)
        }
    }
}

/// The plan of a junction table: its ends, and nothing for the columns the relation (or
/// nothing) declares.
fn junction_plan(headers: &[String], j: junction::Junction) -> TablePlan {
    let mut columns: Vec<Option<HeaderRole>> = vec![None; headers.len()];
    for (c, ty) in &j.ends {
        columns[*c] = Some(HeaderRole::Entity {
            ty: ty.clone(),
            rel: None,
        });
    }
    for (c, role) in &j.described {
        columns[*c] = Some(role.clone());
    }
    tracing::info!(
        ends = ?j.ends.iter().map(|(c, t)| format!("{}: {t}", headers[*c])).collect::<Vec<_>>(),
        relations = ?j.links.iter().map(|(r, s, t)| format!("{r} {} -> {}", headers[*s], headers[*t])).collect::<Vec<_>>(),
        undecided = ?j.undecided.iter().map(|u| &u.relations).collect::<Vec<_>>(),
        "junction table: no row type, key columns name the ends of a relation"
    );
    TablePlan {
        columns,
        junction: Some(j),
        ..Default::default()
    }
}

/// `student_name` beside `student_id` is that student's name, not a second student: an
/// entity column that spells a type whose key column the table also has becomes a property
/// of the entity the key column names.
fn attach_names(schema: &OntologySchema, headers: &[String], plan: &mut TablePlan) {
    let ty_of = |r: &HeaderRole| match r {
        HeaderRole::Entity { ty, .. } => Some(ty.clone()),
        _ => None,
    };
    let keyed: Vec<(usize, String)> = plan
        .columns
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((i, ty_of(r.as_ref()?)?)))
        .chain(
            plan.references
                .iter()
                .filter_map(|(i, r)| Some((*i, ty_of(r)?))),
        )
        .filter(|(i, ty)| junction::key_type(schema, &headers[*i]).is_some_and(|t| t.name == *ty))
        .collect();
    for (i, h) in headers.iter().enumerate() {
        let Some(ty) = plan.columns[i].as_ref().and_then(ty_of) else {
            continue;
        };
        let one_key = keyed.iter().filter(|(_, t)| *t == ty).count() == 1;
        if !one_key || keyed.iter().any(|(c, _)| *c == i) {
            continue;
        }
        let Some(et) = junction::named_type(schema, h).filter(|t| t.name == ty) else {
            continue;
        };
        let p = exact_prop(et, h).unwrap_or_else(|| "name".into());
        tracing::debug!(header = %h, entity_type = %ty, property = %p, "column describes the entity its key column names");
        plan.columns[i] = Some(HeaderRole::Prop(ty, p));
    }
}

/// [`plan_named`] for a table without a name.
pub fn plan(schema: &OntologySchema, headers: &[String], rows: &[Vec<Option<Cell>>]) -> TablePlan {
    plan_named(schema, headers, rows, None)
}

/// Maps a table's headers (and, for ties, the shape of its first rows' cells) to the
/// schema by the rules of this module. `title` is what the table is called (its file,
/// sheet, heading or database table), which picks between relations that fit equally.
pub fn plan_named(
    schema: &OntologySchema,
    headers: &[String],
    rows: &[Vec<Option<Cell>>],
    title: Option<&str>,
) -> TablePlan {
    let row = row_type(schema, headers);
    let junction = match row {
        None => junction::detect(schema, headers, rows, title, &[]),
        Some(r) => junction::instead_of_row(schema, r, headers, rows, title),
    };
    if let Some(j) = junction {
        return junction_plan(headers, j);
    }
    let mut out = TablePlan {
        row_type: row.map(|r| r.name.clone()),
        columns: vec![None; headers.len()],
        ..Default::default()
    };
    let row_name = row.map(|r| r.name.as_str());
    let others = other_names(schema, row_name);
    let mut claimed: HashSet<String> = HashSet::new();
    let mut entity_types_named: HashSet<String> = HashSet::new();
    // Rules 1 and 2.
    if let Some(et) = row {
        let names = type_names(et);
        for (i, h) in headers.iter().enumerate() {
            let f = fold(strip_unit(h));
            let role = if names.contains(&f) {
                Some(HeaderRole::Name(et.name.clone()))
            } else if let Some(p) = exact_prop(et, h) {
                Some(if p == "name" {
                    HeaderRole::Name(et.name.clone())
                } else {
                    HeaderRole::Prop(et.name.clone(), p)
                })
            } else {
                entity_col(schema, &et.name, h)
            };
            match &role {
                Some(HeaderRole::Name(_)) => {
                    claimed.insert("name".into());
                }
                Some(HeaderRole::Prop(_, p)) => {
                    claimed.insert(p.clone());
                }
                Some(HeaderRole::Entity { ty, .. }) => {
                    entity_types_named.insert(ty.clone());
                }
                None => {}
            }
            // The row type's own property that is another type's key or linked entity
            // column: both roles, when a relation joins the two types.
            if let Some(HeaderRole::Prop(_, p)) = &role {
                let mut referenced = false;
                if let Some(o) = junction::key_type(schema, h).filter(|o| o.name != et.name) {
                    let rel = key_link(schema, &et.name, &o.name, &f);
                    if !matches!(&rel, Err(fits) if fits.is_empty()) {
                        tracing::info!(header = %h, row_type = %et.name, references = %o.name, "column is the row's own property and another type's key");
                        out.references.push((
                            i,
                            HeaderRole::Entity {
                                ty: o.name.clone(),
                                rel: rel.ok(),
                            },
                        ));
                        entity_types_named.insert(o.name.clone());
                        referenced = true;
                    }
                }
                if !referenced && !et.keys.contains(p) {
                    if let Some(HeaderRole::Entity {
                        ty,
                        rel: Some((rel_name, row_is_source)),
                    }) = entity_col(schema, &et.name, h)
                    {
                        tracing::info!(header = %h, row_type = %et.name, references = %ty, relation = %rel_name, "non-key property column also references a linked entity type");
                        entity_types_named.insert(ty.clone());
                        out.references.push((
                            i,
                            HeaderRole::Entity {
                                ty,
                                rel: Some((rel_name, row_is_source)),
                            },
                        ));
                    }
                }
            }
            out.columns[i] = role;
        }
    }
    // The key of a type no relation joins to the row but one joins to a type the row
    // references (Product, in order lines whose schema says Order CONTAINS Product).
    if row.is_some() {
        for (i, h) in headers.iter().enumerate() {
            if out.columns[i].is_some() {
                continue;
            }
            let Some(et) = junction::key_type(schema, h) else {
                continue;
            };
            if entity_types_named
                .iter()
                .any(|t| *t != et.name && !junction::joining(schema, t, &et.name).is_empty())
            {
                out.columns[i] = Some(HeaderRole::Entity {
                    ty: et.name.clone(),
                    rel: None,
                });
            }
        }
    }
    // Rules 3 and 4 on the open columns; two columns that reach the same property both
    // stay open.
    let mut wanted: Vec<(usize, HeaderRole)> = Vec::new();
    for (i, h) in headers.iter().enumerate() {
        if out.columns[i].is_some() {
            continue;
        }
        match row {
            Some(et) => match loose_prop(et, h, rows, i, &claimed, &others) {
                Loose::One(p) => wanted.push((
                    i,
                    if p == "name" {
                        HeaderRole::Name(et.name.clone())
                    } else {
                        HeaderRole::Prop(et.name.clone(), p)
                    },
                )),
                Loose::Tie(c) => out.ambiguous.push((i, c)),
                Loose::None => {
                    // A column behind another type's name or abbreviation
                    // (`dept`, `dept_location`, `customer_email`).
                    match prefixed_role(schema, et, h, &claimed) {
                        Prefixed::Role(role) => {
                            wanted.push((i, role));
                            continue;
                        }
                        Prefixed::Tie(types) => {
                            out.ambiguous.push((i, types));
                            continue;
                        }
                        Prefixed::None => {}
                    }
                    // A type an exact column already names keeps that one column.
                    if let Some(ty) =
                        loose_type(schema, row_name, h).filter(|t| !entity_types_named.contains(t))
                    {
                        let f = fold(strip_unit(h));
                        let rel = link(schema, &et.name, &ty, &f);
                        wanted.push((i, HeaderRole::Entity { ty, rel }));
                    }
                }
            },
            None => {
                // No row type: a header that names a type, or a property one type owns.
                if let Some(ty) = loose_type(schema, None, h) {
                    wanted.push((i, HeaderRole::Name(ty)));
                    continue;
                }
                let owners: Vec<(String, String)> = schema
                    .entity_types
                    .iter()
                    .filter_map(|et| {
                        let others = other_names(schema, Some(&et.name));
                        let p = exact_prop(et, h).or_else(|| {
                            match token_props(et, h, &type_names(et), &others).as_slice() {
                                [p] => Some(p.clone()),
                                _ => None,
                            }
                        })?;
                        Some((et.name.clone(), p))
                    })
                    .collect();
                match owners.as_slice() {
                    [(ty, p)] if p == "name" => wanted.push((i, HeaderRole::Name(ty.clone()))),
                    [(ty, p)] => wanted.push((i, HeaderRole::Prop(ty.clone(), p.clone()))),
                    [] => {}
                    many => out
                        .ambiguous
                        .push((i, many.iter().map(|(t, p)| format!("{t}.{p}")).collect())),
                }
            }
        }
    }
    let key = |r: &HeaderRole| match r {
        HeaderRole::Name(t) => format!("{t}.name"),
        HeaderRole::Prop(t, p) => format!("{t}.{p}"),
        HeaderRole::Entity { ty, .. } => format!("@{ty}"),
    };
    for (i, role) in &wanted {
        let k = key(role);
        let clash = wanted.iter().any(|(j, r)| j != i && key(r) == k);
        if clash && !matches!(role, HeaderRole::Entity { .. }) {
            let what = match role {
                HeaderRole::Name(_) => "name".to_string(),
                HeaderRole::Prop(_, p) => p.clone(),
                HeaderRole::Entity { ty, .. } => ty.clone(),
            };
            out.ambiguous.push((*i, vec![what]));
            continue;
        }
        out.columns[*i] = Some(role.clone());
        tracing::info!(header = %headers[*i], role = ?role, "header matched by its words, the dictionary or its cells");
    }
    // A column no rule named whose values are the names of entities this table makes
    // (`manager` holding employees' names): the one relation they can stand for.
    if let Some(et) = row {
        for i in 0..headers.len() {
            if out.columns[i].is_some() || out.ambiguous.iter().any(|(c, _)| *c == i) {
                continue;
            }
            match by_values(schema, et, &out.columns, rows, i) {
                ByValues::Role(role) => {
                    tracing::info!(header = %headers[i], role = ?role, "column matched to a relation by its values");
                    out.columns[i] = Some(role);
                }
                ByValues::Tie(rels) => out.ambiguous.push((i, rels)),
                ByValues::None => {}
            }
        }
    }
    if let Some(et) = row {
        attach_names(schema, headers, &mut out);
        for (i, role) in out
            .columns
            .iter()
            .enumerate()
            .filter_map(|(i, r)| Some((i, r.as_ref()?)))
            .chain(out.references.iter().map(|(i, r)| (*i, r)))
        {
            let HeaderRole::Entity { ty, rel: None } = role else {
                continue;
            };
            if let Err(relations) = key_link(schema, &et.name, ty, &fold(strip_unit(&headers[i]))) {
                if relations.len() > 1 {
                    out.undecided.push(junction::Undecided {
                        columns: (None, i),
                        types: (et.name.clone(), ty.clone()),
                        relations,
                    });
                }
            }
        }
    }
    // A key several types share names none of them.
    for (i, h) in headers.iter().enumerate() {
        if out.columns[i].is_some() || out.ambiguous.iter().any(|(c, _)| *c == i) {
            continue;
        }
        let owners = junction::key_types(schema, h);
        if owners.len() > 1 {
            let names = owners
                .iter()
                .filter_map(|t| Some(format!("{}.{}", t.name, junction::single_key(schema, t)?)))
                .collect();
            out.ambiguous.push((i, names));
        }
    }
    out.ambiguous.sort();
    for (i, cands) in &out.ambiguous {
        tracing::info!(header = %headers[*i], candidates = ?cands, "header fits more than one property; left unmatched");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> OntologySchema {
        serde_yaml::from_str(
            r#"
entity_types:
  - name: Person
    properties:
      name: { type: string, required: true }
      title: { type: string }
      email: { type: string }
      started: { type: date }
    keys: [name]
  - name: Company
    synonyms: [회사]
    properties:
      name: { type: string, required: true }
relation_types:
  - { name: EMPLOYED_BY, source: Person, target: Company }
"#,
        )
        .unwrap()
    }

    fn heads(s: &str) -> Vec<String> {
        s.split(',').map(str::to_string).collect()
    }

    fn cells(rows: &[&[&str]]) -> Vec<Vec<Option<Cell>>> {
        rows.iter()
            .map(|r| {
                r.iter()
                    .map(|v| {
                        Some(Cell {
                            value: v.to_string(),
                            char_start: 0,
                            char_end: v.chars().count(),
                        })
                    })
                    .collect()
            })
            .collect()
    }

    fn prop(p: &str) -> Option<HeaderRole> {
        Some(HeaderRole::Prop("Person".into(), p.into()))
    }

    fn name() -> Option<HeaderRole> {
        Some(HeaderRole::Name("Person".into()))
    }

    fn employer() -> Option<HeaderRole> {
        Some(HeaderRole::Entity {
            ty: "Company".into(),
            rel: Some(("EMPLOYED_BY".into(), true)),
        })
    }

    #[test]
    fn abbreviations_begin_with_three_letters_of_the_name() {
        assert!(abbreviates("dept", "department"));
        assert!(abbreviates("org", "organization"));
        assert!(abbreviates("cust", "customer"));
        assert!(!abbreviates("de", "department"));
        assert!(!abbreviates("date", "department"));
        assert!(!abbreviates("depot", "department"));
        assert!(!abbreviates("department", "department"));
        assert!(!abbreviates("depart", "department"));
    }

    #[test]
    fn prefixed_columns_are_referenced_types_not_the_row() {
        let s: OntologySchema = serde_yaml::from_str(
            r#"
entity_types:
  - name: Employee
    keys: [name]
    properties: { name: { type: string }, email: { type: string } }
  - name: Department
    keys: [name]
    properties: { name: { type: string }, location: { type: string } }
relation_types:
  - { name: WORKS_IN, source: Employee, target: Department }
"#,
        )
        .unwrap();
        let works_in = || {
            Some(HeaderRole::Entity {
                ty: "Department".into(),
                rel: Some(("WORKS_IN".into(), true)),
            })
        };
        let location = || Some(HeaderRole::Prop("Department".into(), "location".into()));
        let emp = |c: &str| plan(&s, &heads(c), &[]);
        let p = emp("name,email,department_name,department_location");
        assert_eq!(p.row_type.as_deref(), Some("Employee"));
        assert_eq!(p.columns[2], works_in());
        assert_eq!(p.columns[3], location());
        let p = emp("name,email,dept,dept_location");
        assert_eq!(p.row_type.as_deref(), Some("Employee"));
        assert_eq!(p.columns[2], works_in());
        assert_eq!(p.columns[3], location());
        // `<row type><prop>` is still the row's own property.
        let p = emp("employee_name,email,department_name");
        assert_eq!(p.row_type.as_deref(), Some("Employee"));
        assert_eq!(p.columns[0], Some(HeaderRole::Name("Employee".into())));
        assert_eq!(p.columns[2], works_in());
    }

    #[test]
    fn tokens_split_case_separators_and_brackets() {
        assert_eq!(tokens("Full Name"), vec!["full", "name"]);
        assert_eq!(tokens("startDate (UTC)"), vec!["start", "date"]);
        assert_eq!(tokens("E-mail"), vec!["e", "mail"]);
        assert_eq!(tokens("job_title"), vec!["job", "title"]);
        assert_eq!(tokens("이름"), vec!["이름"]);
        assert_eq!(stem("started"), "start");
        assert_eq!(canon("성명"), "name");
        assert_eq!(canon("courriel"), "email");
    }

    #[test]
    fn practical_headers_match_without_a_model() {
        let s = schema();
        let p = plan(
            &s,
            &heads("Full Name,Job Title,Employer,Start Date,Salary"),
            &[],
        );
        assert_eq!(p.row_type.as_deref(), Some("Person"));
        assert_eq!(
            p.columns,
            vec![name(), prop("title"), employer(), prop("started"), None]
        );
        let p = plan(&s, &heads("Employee Name,Job Title,E-mail,Company"), &[]);
        assert_eq!(p.row_type.as_deref(), Some("Person"));
        assert_eq!(
            p.columns,
            vec![
                name(),
                prop("title"),
                prop("email"),
                Some(HeaderRole::Entity {
                    ty: "Company".into(),
                    rel: Some(("EMPLOYED_BY".into(), true)),
                })
            ]
        );
        let p = plan(&s, &heads("이름,직함,이메일,회사"), &[]);
        assert_eq!(
            p.columns,
            vec![name(), prop("title"), prop("email"), employer()]
        );
        let p = plan(&s, &heads("Name,Title,Email,Employer,Start Date"), &[]);
        assert_eq!(p.columns[4], prop("started"));
    }

    #[test]
    fn exact_headers_keep_their_old_mapping() {
        let s = schema();
        let p = plan(&s, &heads("name,title,company"), &[]);
        assert_eq!(
            p.columns,
            vec![
                name(),
                prop("title"),
                Some(HeaderRole::Entity {
                    ty: "Company".into(),
                    rel: Some(("EMPLOYED_BY".into(), true)),
                })
            ]
        );
        assert!(p.ambiguous.is_empty());
    }

    #[test]
    fn ties_stay_open_and_shape_only_breaks_them() {
        let s: OntologySchema = serde_yaml::from_str(
            r#"
entity_types:
  - name: Person
    properties:
      name: { type: string }
      title: { type: string }
      email: { type: string }
      started: { type: date }
      ended: { type: date }
"#,
        )
        .unwrap();
        let h = heads("Name,Title,Date,Contact");
        let rows = cells(&[&["Mina Park", "CTO", "2021-03-01", "mina@lumen.io"]]);
        let p = plan(&s, &h, &rows);
        assert_eq!(p.columns[2], None, "two date properties: no guess");
        assert_eq!(
            p.ambiguous,
            vec![(2, vec!["ended".to_string(), "started".to_string()])]
        );
        assert_eq!(
            p.columns[3],
            prop("email"),
            "`@` cells pick the email property"
        );
        let w = p.warnings(&h, &[2]);
        assert_eq!(
            w,
            vec!["column \"Date\" matches nothing in the schema (it fits ended and started equally, so it was left out)"]
        );

        // One date property: a `Date` column of dates goes to it, one of words does not.
        let one: OntologySchema = serde_yaml::from_str(
            "entity_types:\n  - name: Person\n    properties:\n      name: { type: string }\n      title: { type: string }\n      started: { type: date }\n",
        )
        .unwrap();
        let rows = cells(&[&["Mina", "CTO", "2021-03-01"]]);
        let p = plan(&one, &heads("Name,Title,Date"), &rows);
        assert_eq!(p.columns[2], prop("started"));
        let rows = cells(&[&["Mina", "CTO", "soon"]]);
        let p = plan(&one, &heads("Name,Title,Date"), &rows);
        assert_eq!(p.columns[2], None);
        // Two columns reaching the same property: neither gets it.
        let h = heads("Full Name,Display Name,started");
        let p = plan(&one, &h, &[]);
        assert_eq!(p.columns[0], None);
        assert_eq!(p.columns[1], None);
        assert_eq!(
            p.warnings(&h, &[1]),
            vec!["column \"Display Name\" matches nothing in the schema (another column fits name too, so both were left out)"]
        );
    }

    #[test]
    fn a_header_several_types_own_stays_open_and_says_so() {
        let s: OntologySchema = serde_yaml::from_str(
            "entity_types:\n  - name: Agent\n    properties: { name: { type: string } }\n  - name: Robot\n    properties: { name: { type: string } }\n  - name: Team\n    properties: { name: { type: string } }\n",
        )
        .unwrap();
        let h = heads("name");
        let p = plan(&s, &h, &[]);
        assert_eq!(p.columns, vec![None]);
        assert_eq!(
            p.warnings(&h, &[0]),
            vec!["column \"name\" matches nothing in the schema (it fits Agent.name, Robot.name and Team.name equally, so it was left out)"]
        );
    }

    #[test]
    fn aliases_and_name_parts() {
        let s: OntologySchema = serde_yaml::from_str(
            r#"
entity_types:
  - name: Person
    properties:
      name: { type: string }
      salary: { type: number, aliases: [Gehalt, 연봉] }
      title: { type: string }
"#,
        )
        .unwrap();
        let p = plan(&s, &heads("Name,연봉,Title"), &[]);
        assert_eq!(p.columns[1], prop("salary"));
        let p = plan(&s, &heads("First Name,Last Name,Title,Gehalt"), &[]);
        assert_eq!(p.columns[0], None, "a first name is not the name");
        assert_eq!(p.columns[1], None);
        assert_eq!(p.columns[3], prop("salary"));
        // Another type's name is never a modifier: `Company Name` is not Person.name.
        let s = schema();
        let p = plan(&s, &heads("Full Name,Company Name,Job Title"), &[]);
        assert_eq!(p.columns[0], name());
        assert_eq!(p.columns[1], employer());
    }

    #[test]
    fn non_key_property_matching_entity_col_adds_reference_without_touching_own_key() {
        let induced: OntologySchema = serde_yaml::from_str(
            r#"
entity_types:
  - name: Person
    keys: [name]
    properties:
      name: { type: string, required: true }
      role: { type: string }
      language: { type: string }
      organization: { type: string }
  - name: Language
    keys: [name]
    properties:
      name: { type: string, required: true }
  - name: Organization
    keys: [name]
    properties:
      name: { type: string, required: true }
relation_types:
  - { name: HAS_LANGUAGE, source: Person, target: Language }
  - { name: HAS_ORGANIZATION, source: Person, target: Organization }
"#,
        )
        .unwrap();
        let p = plan(&induced, &heads("person,role,language,organization"), &[]);
        assert_eq!(p.row_type.as_deref(), Some("Person"));
        assert_eq!(
            p.columns,
            vec![name(), prop("role"), prop("language"), prop("organization"),]
        );
        assert_eq!(
            p.references,
            vec![
                (
                    2,
                    HeaderRole::Entity {
                        ty: "Language".into(),
                        rel: Some(("HAS_LANGUAGE".into(), true)),
                    }
                ),
                (
                    3,
                    HeaderRole::Entity {
                        ty: "Organization".into(),
                        rel: Some(("HAS_ORGANIZATION".into(), true)),
                    }
                ),
            ]
        );

        // A type's own key property (`product_id` on `Product`) must not gain an incoming
        // `entity_col` reference from `Order --HAS_PRODUCT--> Product`.
        let keyed: OntologySchema = serde_yaml::from_str(
            r#"
entity_types:
  - name: Product
    keys: [product_id]
    properties:
      product_id: { type: string, required: true }
      name: { type: string }
  - name: Order
    keys: [order_id]
    properties:
      order_id: { type: string, required: true }
relation_types:
  - { name: HAS_PRODUCT, source: Order, target: Product }
"#,
        )
        .unwrap();
        let p = plan(&keyed, &heads("product_id,name"), &[]);
        assert_eq!(p.row_type.as_deref(), Some("Product"));
        assert!(p.references.is_empty(), "{:?}", p.references);
    }
}
