//! Reads GraphQL SDL (`.graphql`, `.gql`) into an [`OntologySchema`].
//!
//! Mapping rules (aligned with `meta-ontology-lean`'s `MetaOntology/Read/GraphqlSdl.lean`):
//! - `type Name { ... }` / `interface Name { ... }` -> [`EntityTypeDef`] (preceding `"""..."""`
//!   or `"..."` descriptions are kept in `description`).
//! - `implements Parent1 & Parent2` -> first parent becomes `subclass_of`; additional parents
//!   are reported as warnings.
//! - `enum Name { A B C }` -> `PropertyDef.enum_values` on fields referencing `Name`.
//! - `union U = A | B` -> [`EntityTypeDef`] `U`, with members `A`, `B` getting
//!   `subclass_of: Some("U")` (conflicting existing parents are reported as warnings).
//! - Scalar (`String`, `Int`->`integer`, `Float`->`number`, `Boolean`->`boolean`,
//!   `ID`->`string`, custom scalar->`string`) and `enum` fields -> [`PropertyDef`] (`!` sets
//!   `required: true`).
//! - Fields referencing declared object/interface/union types -> [`RelationTypeDef`]
//!   (`many_to_one` for non-list, `many_to_many` for `[T]`; outer `!` adds a
//!   `relation_count` constraint with `min: 1`).
//! - `ID!` fields and fields annotated with `@key` / `@unique` -> `EntityTypeDef.keys`
//!   (`@unique` also adds a `unique` constraint).
//! - Unsupported constructs (`scalar`, `input`, `directive`, `schema`, `extend`, field
//!   arguments `(arg: Type)`, and `@directive` other than `@key`/`@unique`) are reported in
//!   the returned warnings rather than silently dropped.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

use super::turtle::upper_snake;
use super::{EntityTypeDef, OntologySchema, PropertyDef, RelationTypeDef, SchemaConstraint};

const TOP_LEVEL_KEYWORDS: &[&str] = &[
    "type",
    "interface",
    "enum",
    "union",
    "input",
    "scalar",
    "schema",
    "directive",
    "extend",
];

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Name(String),
    Str(String),
    Punct(char),
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < chars.len() {
        let ch = chars[i];
        // Whitespace and commas are insignificant in GraphQL SDL.
        if ch.is_whitespace() || ch == ',' || ch == '\u{feff}' {
            i += 1;
            continue;
        }
        // `# ...` line comments.
        if ch == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Block string `"""..."""`.
        if ch == '"' && chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"') {
            i += 3;
            let mut buf = String::new();
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '\\'
                    && chars.get(i + 1) == Some(&'"')
                    && chars.get(i + 2) == Some(&'"')
                    && chars.get(i + 3) == Some(&'"')
                {
                    buf.push_str("\"\"\"");
                    i += 4;
                    continue;
                }
                if chars[i] == '"'
                    && chars.get(i + 1) == Some(&'"')
                    && chars.get(i + 2) == Some(&'"')
                {
                    i += 3;
                    closed = true;
                    break;
                }
                buf.push(chars[i]);
                i += 1;
            }
            if !closed {
                return Err("unterminated block string `\"\"\"`".into());
            }
            out.push(Tok::Str(clean_block_string(&buf)));
            continue;
        }
        // Regular string `"..."`.
        if ch == '"' {
            i += 1;
            let mut buf = String::new();
            let mut closed = false;
            while i < chars.len() {
                match chars[i] {
                    '\\' => {
                        i += 1;
                        if i < chars.len() {
                            match chars[i] {
                                'n' => buf.push('\n'),
                                'r' => buf.push('\r'),
                                't' => buf.push('\t'),
                                '"' => buf.push('"'),
                                '\\' => buf.push('\\'),
                                other => buf.push(other),
                            }
                            i += 1;
                        }
                    }
                    '"' => {
                        i += 1;
                        closed = true;
                        break;
                    }
                    other => {
                        buf.push(other);
                        i += 1;
                    }
                }
            }
            if !closed {
                return Err("unterminated string literal".into());
            }
            out.push(Tok::Str(buf.trim().to_string()));
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.push(Tok::Name(chars[start..i].iter().collect()));
            continue;
        }
        // Numbers (can appear in default values or directive arguments).
        if ch.is_ascii_digit() || (ch == '-' && chars.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '.' | '+' | '-'))
            {
                i += 1;
            }
            out.push(Tok::Name(chars[start..i].iter().collect()));
            continue;
        }
        out.push(Tok::Punct(ch));
        i += 1;
    }
    Ok(out)
}

fn clean_block_string(raw: &str) -> String {
    let lines: Vec<&str> = raw.lines().map(str::trim).collect();
    let start = lines.iter().position(|l| !l.is_empty()).unwrap_or(0);
    let end = lines
        .iter()
        .rposition(|l| !l.is_empty())
        .map(|idx| idx + 1)
        .unwrap_or(0);
    if start >= end {
        String::new()
    } else {
        lines[start..end].join("\n")
    }
}

/// Content-based detection for GraphQL SDL: skips `#` comments and `"""..."""` / `"..."`
/// descriptions, then checks for a top-level GraphQL SDL keyword (`type`, `interface`,
/// `enum`, `union`, `input`, `scalar`, `schema`, `directive`, `extend`) combined with `{`
/// or `=`.
pub fn looks_like_graphql(raw: &str) -> bool {
    let Ok(toks) = lex(raw) else { return false };
    let mut idx = 0;
    while matches!(toks.get(idx), Some(Tok::Str(_))) {
        idx += 1;
    }
    let Some(Tok::Name(first)) = toks.get(idx) else {
        return false;
    };
    if !TOP_LEVEL_KEYWORDS.contains(&first.as_str()) {
        return false;
    }
    // Reject YAML mappings such as `type: Person`.
    if matches!(toks.get(idx + 1), Some(Tok::Punct(':'))) {
        return false;
    }
    toks.iter()
        .any(|t| matches!(t, Tok::Punct('{') | Tok::Punct('=')))
}

#[derive(Default)]
struct Unread(Vec<(&'static str, Vec<String>)>);

impl Unread {
    fn add(&mut self, kind: &'static str, item: String) {
        match self.0.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, items)) => items.push(item),
            None => self.0.push((kind, vec![item])),
        }
    }

    fn warnings(self) -> Vec<String> {
        self.0
            .into_iter()
            .map(|(kind, items)| {
                let shown: Vec<&str> = items.iter().take(5).map(String::as_str).collect();
                let more = if items.len() > shown.len() {
                    "; ..."
                } else {
                    ""
                };
                format!(
                    "GraphQL SDL schema: {kind} not read ({}): {}{more}",
                    items.len(),
                    shown.join("; ")
                )
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
struct ParsedDirective {
    name: String,
    args: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
struct ParsedTypeRef {
    named: String,
    is_list: bool,
    is_non_null: bool,
}

#[derive(Debug, Clone)]
struct ParsedField {
    name: String,
    description: Option<String>,
    ty: ParsedTypeRef,
    directives: Vec<ParsedDirective>,
}

#[derive(Debug, Clone)]
struct ParsedObject {
    name: String,
    description: Option<String>,
    implements: Vec<String>,
    directives: Vec<ParsedDirective>,
    fields: Vec<ParsedField>,
}

#[derive(Debug, Clone)]
struct ParsedUnion {
    name: String,
    description: Option<String>,
    members: Vec<String>,
    directives: Vec<ParsedDirective>,
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    unread: Unread,
}

impl Parser {
    fn new(toks: Vec<Tok>) -> Self {
        Self {
            toks,
            pos: 0,
            unread: Unread::default(),
        }
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<Tok> {
        if self.pos < self.toks.len() {
            let t = self.toks[self.pos].clone();
            self.pos += 1;
            Some(t)
        } else {
            None
        }
    }

    fn eat_punct(&mut self, ch: char) -> bool {
        if matches!(self.peek(), Some(Tok::Punct(c)) if *c == ch) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_name(&mut self, ctx: &str) -> Result<String, String> {
        match self.next() {
            Some(Tok::Name(n)) => Ok(n),
            other => Err(format!("expected identifier in {ctx}, got {other:?}")),
        }
    }

    fn skip_balanced(&mut self, open: char, close: char) -> Result<(), String> {
        if !self.eat_punct(open) {
            return Ok(());
        }
        let mut depth = 1usize;
        while let Some(tok) = self.next() {
            match tok {
                Tok::Punct(c) if c == open => depth += 1,
                Tok::Punct(c) if c == close => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        Err(format!("unclosed `{open}`"))
    }

    fn parse_directives(&mut self) -> Result<Vec<ParsedDirective>, String> {
        let mut out = Vec::new();
        while self.eat_punct('@') {
            let name = self.expect_name("directive")?;
            let mut args = BTreeMap::new();
            if self.eat_punct('(') {
                let mut depth = 1usize;
                while depth > 0 {
                    match self.peek() {
                        None => return Err(format!("unclosed arguments on directive @{name}")),
                        Some(Tok::Punct(')')) => {
                            self.pos += 1;
                            depth -= 1;
                        }
                        Some(Tok::Name(arg_name)) if depth == 1 => {
                            let arg_name = arg_name.clone();
                            self.pos += 1;
                            if self.eat_punct(':') {
                                match self.peek() {
                                    Some(Tok::Str(s)) => {
                                        args.insert(arg_name, s.clone());
                                        self.pos += 1;
                                    }
                                    Some(Tok::Name(v)) => {
                                        args.insert(arg_name, v.clone());
                                        self.pos += 1;
                                    }
                                    Some(Tok::Punct('[')) => {
                                        self.skip_balanced('[', ']')?;
                                    }
                                    Some(Tok::Punct('{')) => {
                                        self.skip_balanced('{', '}')?;
                                    }
                                    _ => {
                                        self.pos += 1;
                                    }
                                }
                            }
                        }
                        Some(Tok::Punct('(')) => {
                            self.pos += 1;
                            depth += 1;
                        }
                        _ => {
                            self.pos += 1;
                        }
                    }
                }
            }
            out.push(ParsedDirective { name, args });
        }
        Ok(out)
    }

    fn parse_type_ref(&mut self) -> Result<ParsedTypeRef, String> {
        if self.eat_punct('[') {
            let inner = self.parse_type_ref()?;
            if !self.eat_punct(']') {
                return Err("expected `]` in list type".into());
            }
            let is_non_null = self.eat_punct('!');
            Ok(ParsedTypeRef {
                named: inner.named,
                is_list: true,
                is_non_null,
            })
        } else {
            let named = self.expect_name("field type")?;
            let is_non_null = self.eat_punct('!');
            Ok(ParsedTypeRef {
                named,
                is_list: false,
                is_non_null,
            })
        }
    }

    fn parse_object_or_interface(
        &mut self,
        description: Option<String>,
    ) -> Result<ParsedObject, String> {
        let name = self.expect_name("type/interface")?;
        let mut implements = Vec::new();
        if matches!(self.peek(), Some(Tok::Name(k)) if k == "implements") {
            self.pos += 1;
            self.eat_punct('&');
            implements.push(self.expect_name("implements clause")?);
            while self.eat_punct('&') {
                implements.push(self.expect_name("implements clause")?);
            }
        }
        let directives = self.parse_directives()?;
        let mut fields = Vec::new();
        if self.eat_punct('{') {
            while !self.eat_punct('}') {
                if self.peek().is_none() {
                    return Err(format!("unclosed `{{` in `{name}`"));
                }
                let field_desc = match self.peek() {
                    Some(Tok::Str(s)) => {
                        let s = s.clone();
                        self.pos += 1;
                        (!s.is_empty()).then_some(s)
                    }
                    _ => None,
                };
                let field_name = self.expect_name(&format!("field of `{name}`"))?;
                if matches!(self.peek(), Some(Tok::Punct('('))) {
                    self.skip_balanced('(', ')')?;
                    self.unread
                        .add("field arguments", format!("{name}.{field_name}"));
                }
                if !self.eat_punct(':') {
                    return Err(format!("expected `:` after field `{name}.{field_name}`"));
                }
                let ty = self.parse_type_ref()?;
                let field_dirs = self.parse_directives()?;
                fields.push(ParsedField {
                    name: field_name,
                    description: field_desc,
                    ty,
                    directives: field_dirs,
                });
            }
        }
        Ok(ParsedObject {
            name,
            description,
            implements,
            directives,
            fields,
        })
    }

    fn parse_enum(&mut self) -> Result<(String, Vec<String>), String> {
        let name = self.expect_name("enum")?;
        let dirs = self.parse_directives()?;
        for d in dirs {
            self.unread
                .add("directive", format!("@{} on enum {name}", d.name));
        }
        let mut values = Vec::new();
        if self.eat_punct('{') {
            while !self.eat_punct('}') {
                if self.peek().is_none() {
                    return Err(format!("unclosed `{{` in enum `{name}`"));
                }
                if matches!(self.peek(), Some(Tok::Str(_))) {
                    self.pos += 1;
                }
                let val = self.expect_name(&format!("enum `{name}` value"))?;
                let vdirs = self.parse_directives()?;
                for d in vdirs {
                    self.unread.add(
                        "directive",
                        format!("@{} on enum value {name}.{val}", d.name),
                    );
                }
                values.push(val);
            }
        }
        Ok((name, values))
    }

    fn parse_union(&mut self, description: Option<String>) -> Result<ParsedUnion, String> {
        let name = self.expect_name("union")?;
        let directives = self.parse_directives()?;
        let mut members = Vec::new();
        if self.eat_punct('=') {
            self.eat_punct('|');
            members.push(self.expect_name(&format!("union `{name}`"))?);
            while self.eat_punct('|') {
                members.push(self.expect_name(&format!("union `{name}`"))?);
            }
        }
        Ok(ParsedUnion {
            name,
            description,
            members,
            directives,
        })
    }

    fn skip_directive_def(&mut self) -> Result<String, String> {
        self.eat_punct('@');
        let name = self.expect_name("directive definition")?;
        if matches!(self.peek(), Some(Tok::Punct('('))) {
            self.skip_balanced('(', ')')?;
        }
        if matches!(self.peek(), Some(Tok::Name(k)) if k == "repeatable") {
            self.pos += 1;
        }
        if matches!(self.peek(), Some(Tok::Name(k)) if k == "on") {
            self.pos += 1;
            self.eat_punct('|');
            let _ = self.expect_name("directive location")?;
            while self.eat_punct('|') {
                let _ = self.expect_name("directive location")?;
            }
        }
        Ok(name)
    }

    fn skip_extend(&mut self) -> Result<String, String> {
        let kind = self.expect_name("extend")?;
        let target = if kind == "schema" {
            "schema".to_string()
        } else {
            self.expect_name(&format!("extend {kind}"))?
        };
        if matches!(self.peek(), Some(Tok::Name(k)) if k == "implements") {
            self.pos += 1;
            self.eat_punct('&');
            let _ = self.expect_name("extend implements")?;
            while self.eat_punct('&') {
                let _ = self.expect_name("extend implements")?;
            }
        }
        let _ = self.parse_directives()?;
        if matches!(self.peek(), Some(Tok::Punct('{'))) {
            self.skip_balanced('{', '}')?;
        } else if self.eat_punct('=') {
            self.eat_punct('|');
            let _ = self.expect_name("extend union")?;
            while self.eat_punct('|') {
                let _ = self.expect_name("extend union")?;
            }
        }
        Ok(format!("{kind} {target}"))
    }
}

fn scalar_type(name: &str) -> Option<&'static str> {
    match name {
        "String" | "ID" => Some("string"),
        "Int" => Some("integer"),
        "Float" => Some("number"),
        "Boolean" => Some("boolean"),
        _ => None,
    }
}

fn is_key_directive(name: &str) -> bool {
    matches!(name, "key" | "unique")
}

/// Parses GraphQL SDL text into an [`OntologySchema`] plus warnings for any constructs
/// that the schema model cannot represent directly.
pub fn schema_from_graphql_with_warnings(
    raw: &str,
) -> Result<(OntologySchema, Vec<String>), String> {
    let toks = lex(raw)?;
    let mut p = Parser::new(toks);

    let mut objects: Vec<ParsedObject> = Vec::new();
    let mut enums: HashMap<String, Vec<String>> = HashMap::new();
    let mut unions: Vec<ParsedUnion> = Vec::new();
    let mut custom_scalars: HashSet<String> = HashSet::new();

    while p.peek().is_some() {
        let description = match p.peek() {
            Some(Tok::Str(s)) => {
                let s = s.clone();
                p.pos += 1;
                (!s.is_empty()).then_some(s)
            }
            _ => None,
        };
        let Some(Tok::Name(kw)) = p.next() else {
            return Err("unexpected token at top level of GraphQL SDL".into());
        };
        match kw.as_str() {
            "type" | "interface" => {
                objects.push(p.parse_object_or_interface(description)?);
            }
            "enum" => {
                let (name, values) = p.parse_enum()?;
                enums.insert(name, values);
            }
            "union" => {
                unions.push(p.parse_union(description)?);
            }
            "scalar" => {
                let name = p.expect_name("scalar")?;
                let _ = p.parse_directives()?;
                custom_scalars.insert(name.clone());
                p.unread.add("scalar", name);
            }
            "input" => {
                let name = p.expect_name("input")?;
                let _ = p.parse_directives()?;
                if matches!(p.peek(), Some(Tok::Punct('{'))) {
                    p.skip_balanced('{', '}')?;
                }
                p.unread.add("input", name);
            }
            "schema" => {
                let _ = p.parse_directives()?;
                if matches!(p.peek(), Some(Tok::Punct('{'))) {
                    p.skip_balanced('{', '}')?;
                }
                p.unread.add("schema", "schema".into());
            }
            "directive" => {
                let name = p.skip_directive_def()?;
                p.unread.add("directive definition", format!("@{name}"));
            }
            "extend" => {
                let target = p.skip_extend()?;
                p.unread.add("extend", target);
            }
            other => {
                return Err(format!("unexpected top-level keyword `{other}`"));
            }
        }
    }

    if objects.is_empty() && unions.is_empty() {
        return Err("no GraphQL `type`, `interface`, or `union` definitions found".into());
    }

    let declared_entities: HashSet<String> = objects
        .iter()
        .map(|o| o.name.clone())
        .chain(unions.iter().map(|u| u.name.clone()))
        .collect();

    let mut entity_types: Vec<EntityTypeDef> = Vec::new();
    let mut relation_types: Vec<RelationTypeDef> = Vec::new();
    let mut constraints: Vec<SchemaConstraint> = Vec::new();

    for obj in &objects {
        let mut properties = BTreeMap::new();
        let mut keys: Vec<String> = Vec::new();

        // Implements: first parent -> subclass_of, additional parents -> warning.
        let subclass_of = obj.implements.first().cloned();
        for extra in obj.implements.iter().skip(1) {
            p.unread.add(
                "multiple implements",
                format!("{} implements {extra}", obj.name),
            );
        }

        // Type-level directives: `@key(fields: "a b")` adds keys; other directives warn.
        for d in &obj.directives {
            if is_key_directive(&d.name) {
                if let Some(fields_arg) = d.args.get("fields") {
                    for k in fields_arg.split_whitespace() {
                        let k = k.trim();
                        if !k.is_empty() && !keys.iter().any(|existing| existing == k) {
                            keys.push(k.to_string());
                        }
                    }
                }
            } else {
                p.unread
                    .add("directive", format!("@{} on {}", d.name, obj.name));
            }
        }

        for field in &obj.fields {
            let mut has_key_dir = false;
            let mut has_unique_dir = false;
            for d in &field.directives {
                match d.name.as_str() {
                    "key" => has_key_dir = true,
                    "unique" => has_unique_dir = true,
                    other => p.unread.add(
                        "directive",
                        format!("@{other} on {}.{}", obj.name, field.name),
                    ),
                }
            }

            if declared_entities.contains(&field.ty.named) {
                // Relation field referencing a declared object/interface/union type.
                let base = upper_snake(field.name.strip_suffix("_id").unwrap_or(&field.name));
                let mut rel_name = base.clone();
                if relation_types.iter().any(|r| r.name == rel_name) {
                    let prefixed = format!("{}_{}", upper_snake(&obj.name), base);
                    rel_name = prefixed.clone();
                    let mut n = 2usize;
                    while relation_types.iter().any(|r| r.name == rel_name) {
                        rel_name = format!("{prefixed}_{n}");
                        n += 1;
                    }
                }
                let cardinality = if field.ty.is_list {
                    Some("many_to_many".to_string())
                } else {
                    Some("many_to_one".to_string())
                };
                relation_types.push(RelationTypeDef {
                    aliases: Vec::new(),
                    roles: Default::default(),
                    name: rel_name.clone(),
                    description: field.description.clone(),
                    source: obj.name.clone(),
                    target: field.ty.named.clone(),
                    properties: BTreeMap::new(),
                    cardinality,
                    iri: None,
                    iri_source: None,
                    same_as: Vec::new(),
                    subclass_of: None,
                    disjoint_with: Vec::new(),
                    key_columns: Vec::new(),
                    key_name: None,
                    label: None,
                    separator: None,
                });
                if field.ty.is_non_null {
                    constraints.push(SchemaConstraint {
                        kind: "relation_count".to_string(),
                        target: obj.name.clone(),
                        params: json!({
                            "relation": rel_name,
                            "min": 1
                        }),
                    });
                }
                continue;
            }

            // Scalar or enum field -> PropertyDef.
            let (prop_type, enum_values) = if let Some(st) = scalar_type(&field.ty.named) {
                (st.to_string(), None)
            } else if let Some(ev) = enums.get(&field.ty.named) {
                ("string".to_string(), Some(ev.clone()))
            } else if custom_scalars.contains(&field.ty.named) {
                ("string".to_string(), None)
            } else {
                // Unknown external/custom scalar fallback -> string.
                ("string".to_string(), None)
            };

            properties.insert(
                field.name.clone(),
                PropertyDef {
                    prop_type,
                    required: field.ty.is_non_null,
                    description: field.description.clone(),
                    enum_values,
                    unit: None,
                    aliases: Vec::new(),
                },
            );

            let is_id_key = field.ty.named == "ID" && field.ty.is_non_null && !field.ty.is_list;
            if (is_id_key || has_key_dir || has_unique_dir) && !keys.contains(&field.name) {
                keys.push(field.name.clone());
            }
            if has_unique_dir {
                constraints.push(SchemaConstraint {
                    kind: "unique".to_string(),
                    target: format!("{}.{}", obj.name, field.name),
                    params: Value::Null,
                });
            }
        }

        entity_types.push(EntityTypeDef {
            name: obj.name.clone(),
            description: obj.description.clone(),
            properties,
            keys,
            synonyms: Vec::new(),
            iri: None,
            iri_source: None,
            same_as: Vec::new(),
            subclass_of,
            disjoint_with: Vec::new(),
            partition_key: Vec::new(),
            implied_name: false,
            related_synonyms: Vec::new(),
            broad_synonyms: Vec::new(),
            narrow_synonyms: Vec::new(),
            label: None,
        });
    }

    // Unions: create EntityTypeDef for U and assign subclass_of = Some(U) to each member.
    for u in &unions {
        for d in &u.directives {
            if !is_key_directive(&d.name) {
                p.unread
                    .add("directive", format!("@{} on union {}", d.name, u.name));
            }
        }
        if !entity_types.iter().any(|e| e.name == u.name) {
            entity_types.push(EntityTypeDef {
                name: u.name.clone(),
                description: u.description.clone(),
                properties: BTreeMap::new(),
                keys: Vec::new(),
                synonyms: Vec::new(),
                iri: None,
                iri_source: None,
                same_as: Vec::new(),
                subclass_of: None,
                disjoint_with: Vec::new(),
                partition_key: Vec::new(),
                implied_name: false,
                related_synonyms: Vec::new(),
                broad_synonyms: Vec::new(),
                narrow_synonyms: Vec::new(),
                label: None,
            });
        }
        for member in &u.members {
            if let Some(et) = entity_types.iter_mut().find(|e| e.name == *member) {
                match &et.subclass_of {
                    None => et.subclass_of = Some(u.name.clone()),
                    Some(existing) if existing == &u.name => {}
                    Some(existing) => {
                        p.unread.add(
                            "union member parent conflict",
                            format!(
                                "{member} already subclass_of {existing}, skipped union {}",
                                u.name
                            ),
                        );
                    }
                }
            }
        }
    }

    let schema = OntologySchema {
        entity_types,
        relation_types,
        constraints,
        saved_queries: Vec::new(),
    };
    Ok((schema, p.unread.warnings()))
}
