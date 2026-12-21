//! Reads SQL DDL (`.sql`: PostgreSQL, MySQL, SQLite) into an [`OntologySchema`].
//!
//! - `CREATE TABLE` -> an entity type (`team_member` -> `TeamMember`); PostgreSQL
//!   `INHERITS (parent)` -> `subclass_of`, and tables that inherit the same parent are
//!   disjoint (a row lives in exactly one child table; each child names the siblings
//!   declared before it, as `owl:disjointWith` is written once).
//! - columns -> properties with a mapped type (`VARCHAR` -> string, `INT` -> integer,
//!   `NUMERIC` -> number, `BOOLEAN`, `DATE`, `TIMESTAMP` -> datetime).
//! - `PRIMARY KEY` -> `keys`; `UNIQUE` and `NOT NULL` -> `unique` / `required` constraints.
//! - `FOREIGN KEY (col) REFERENCES t` or `col ... REFERENCES t` -> a `many_to_one` relation
//!   type named after the column, as auto-ontology-mcp exports are read
//!   (`employer_id` -> `EMPLOYER`).
//! - `[CONSTRAINT c] FOREIGN KEY (a, b) REFERENCES t [(x, y)]` -> one `many_to_one` relation
//!   type with every column pair in `key_columns` (the referenced columns default to `t`'s
//!   PRIMARY KEY in order), named `C`, else after `t`, and keyed `src(a, b) → t(x, y)` as
//!   auto-ontology-mcp names it. `UNIQUE (a, b)` -> one `unique` constraint whose
//!   `params.properties` lists the columns.
//! - `CHECK (col IN ('a', 'b'))`, MySQL `ENUM('a', 'b')` and PostgreSQL
//!   `CREATE TYPE t AS ENUM (...)` -> `enum_values`.
//! - `COMMENT ON TABLE / COLUMN` -> descriptions; `ALTER TABLE ... ADD [CONSTRAINT]` with the
//!   keys above is read like the inline form.
//! - `PARTITION BY [LINEAR] RANGE|LIST|HASH|KEY [COLUMNS] (...)` (PostgreSQL, MySQL, also
//!   inside mysqldump's `/*!50100 ... */`) -> the type's `partition_key`: a plain column by
//!   name, anything else (`YEAR(created)`) as its SQL text, as auto-ontology-mcp AOM-243
//!   writes `key_parts`. A partition (`CREATE TABLE c PARTITION OF p ...`, `ALTER TABLE p
//!   ATTACH PARTITION c`, nested ones resolved to the top table) is no type of its own: its
//!   rows are rows of `p`, so it is folded into `p` with whatever was declared on it.
//!
//! Everything else that states a rule (other `CHECK`s, triggers, views, functions,
//! `ON DELETE` actions...) is counted by kind and returned as warnings.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::turtle::upper_snake;
use super::{
    EntityTypeDef, KeyColumn, OntologySchema, PropertyDef, RelationTypeDef, SchemaConstraint,
};

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    /// A quoted identifier (`"x"`, `` `x` ``, `[x]`).
    Ident(String),
    Str(String),
    Punct(char),
}

impl Tok {
    fn is_kw(&self, kw: &str) -> bool {
        matches!(self, Tok::Word(w) if w.eq_ignore_ascii_case(kw))
    }

    fn ident(&self) -> Option<String> {
        match self {
            Tok::Word(w) | Tok::Ident(w) => Some(w.clone()),
            _ => None,
        }
    }
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let mut open_partition_comment = false;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '-' && c.get(i + 1) == Some(&'-') || ch == '#' {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && c.get(i + 1) == Some(&'*') && versioned_partition(&c[i..]) {
            // mysqldump's `/*!50100 PARTITION BY ... */`: read the clause, drop the marks.
            i += 3;
            while c.get(i).is_some_and(char::is_ascii_digit) {
                i += 1;
            }
            open_partition_comment = true;
        } else if open_partition_comment && ch == '*' && c.get(i + 1) == Some(&'/') {
            open_partition_comment = false;
            i += 2;
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else if ch == '\'' {
            let mut v = String::new();
            i += 1;
            loop {
                match c.get(i) {
                    None => return Err("SQL: a string is not closed".into()),
                    Some('\'') if c.get(i + 1) == Some(&'\'') => {
                        v.push('\'');
                        i += 2;
                    }
                    Some('\'') => {
                        i += 1;
                        break;
                    }
                    Some(x) => {
                        v.push(*x);
                        i += 1;
                    }
                }
            }
            out.push(Tok::Str(v));
        } else if matches!(ch, '"' | '`' | '[') {
            let close = if ch == '[' { ']' } else { ch };
            let s = i + 1;
            i += 1;
            while i < c.len() && c[i] != close {
                i += 1;
            }
            out.push(Tok::Ident(c[s..i.min(c.len())].iter().collect()));
            i += 1;
        } else if ch.is_alphanumeric() || ch == '_' || ch == '$' {
            let s = i;
            while i < c.len() && (c[i].is_alphanumeric() || matches!(c[i], '_' | '$')) {
                i += 1;
            }
            out.push(Tok::Word(c[s..i].iter().collect()));
        } else {
            out.push(Tok::Punct(ch));
            i += 1;
        }
    }
    Ok(out)
}

/// `text` without the rows of pg_dump's `COPY ... FROM stdin;` blocks (up to the `\.`
/// line): tab-separated data, not SQL, whose quotes would not lex.
fn without_copy_data(text: &str) -> std::borrow::Cow<'_, str> {
    let is_copy = |l: &str| {
        let t = l.trim();
        t.get(..5).is_some_and(|w| w.eq_ignore_ascii_case("COPY "))
            && t.to_ascii_lowercase()
                .trim_end_matches(';')
                .trim_end()
                .ends_with("stdin")
    };
    if !text.lines().any(is_copy) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut in_data = false;
    for line in text.split_inclusive('\n') {
        if in_data {
            in_data = line.trim_end() != "\\.";
            out.push('\n');
            continue;
        }
        in_data = is_copy(line);
        out.push_str(line);
    }
    out.into()
}

/// `/*!NNNNN PARTITION ...`: a versioned comment that holds a partition clause.
fn versioned_partition(c: &[char]) -> bool {
    if c.get(2) != Some(&'!') {
        return false;
    }
    let rest: String = c[3..]
        .iter()
        .skip_while(|x| x.is_ascii_digit())
        .skip_while(|x| x.is_whitespace())
        .take(9)
        .collect();
    rest.eq_ignore_ascii_case("PARTITION")
}

/// True when `text` reads as SQL DDL: its first statement starts with `CREATE`,
/// `ALTER`, `DROP`, `SET`, `BEGIN`, `PRAGMA` or `USE`, and it creates a table somewhere.
pub fn looks_like_sql(text: &str) -> bool {
    let Ok(toks) = lex(text) else { return false };
    let first = toks.first().is_some_and(|t| {
        [
            "CREATE", "ALTER", "DROP", "SET", "BEGIN", "PRAGMA", "USE", "START",
        ]
        .iter()
        .any(|k| t.is_kw(k))
    });
    first
        && toks.iter().enumerate().any(|(i, t)| {
            t.is_kw("CREATE") && toks[i + 1..].iter().take(4).any(|x| x.is_kw("TABLE"))
        })
}

/// `team_member` -> `TeamMember`; a name with capitals is kept.
fn entity_name(table: &str) -> String {
    if table.chars().any(|c| c.is_uppercase()) && !table.contains('_') {
        return table.to_string();
    }
    table
        .split(['_', ' ', '-'])
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut cs = p.chars();
            match cs.next() {
                Some(f) => f
                    .to_uppercase()
                    .chain(cs.flat_map(|c| c.to_lowercase()))
                    .collect(),
                None => String::new(),
            }
        })
        .collect()
}

/// `employer_id` -> `EMPLOYER`, `worksFor` -> `WORKS_FOR` (auto-ontology-mcp's rule).
fn relation_name(column: &str) -> String {
    upper_snake(column.strip_suffix("_id").unwrap_or(column))
}

fn sql_type(words: &[String]) -> &'static str {
    let t = words
        .first()
        .map(|w| w.to_ascii_lowercase())
        .unwrap_or_default();
    match t.as_str() {
        "int" | "integer" | "bigint" | "smallint" | "tinyint" | "mediumint" | "serial"
        | "bigserial" | "smallserial" | "int2" | "int4" | "int8" => "integer",
        "numeric" | "decimal" | "real" | "float" | "double" | "float4" | "float8" | "money" => {
            "number"
        }
        "boolean" | "bool" | "bit" => "boolean",
        "date" => "date",
        "timestamp" | "timestamptz" | "datetime" | "datetime2" => "datetime",
        _ => "string",
    }
}

#[derive(Default)]
struct Table {
    name: String,
    columns: Vec<(String, PropertyDef)>,
    keys: Vec<String>,
    parent: Option<String>,
    /// (column, referenced table)
    fks: Vec<(String, String)>,
    /// Foreign keys over more than one column.
    composite_fks: Vec<CompositeFk>,
    description: Option<String>,
    /// The table this one is a partition of, as `PARTITION OF` or `ATTACH PARTITION`
    /// names it.
    partition_of: Option<String>,
    /// `PARTITION BY ... (key parts)`; `Some([])` for MySQL `KEY ()`, the primary key.
    partition_key: Option<Vec<String>>,
}

/// `[CONSTRAINT name] FOREIGN KEY (cols) REFERENCES target [(target_cols)]` with two or
/// more columns; `target_cols` is empty when the statement leaves them to the target's
/// PRIMARY KEY.
struct CompositeFk {
    name: Option<String>,
    cols: Vec<String>,
    target: String,
    target_cols: Vec<String>,
}

struct Reader {
    tables: Vec<Table>,
    enum_types: BTreeMap<String, Vec<String>>,
    constraints: Vec<SchemaConstraint>,
    /// kind -> targets
    unread: Vec<(String, Vec<String>)>,
    /// `CHECK (col IN ...)` read before its column: (table, column, values).
    pending_enums: Vec<(usize, String, Vec<String>)>,
    /// `ALTER TABLE p ATTACH PARTITION c`: (c, p).
    attached: Vec<(String, String)>,
}

impl Reader {
    fn not_read(&mut self, kind: &str, target: String) {
        match self.unread.iter_mut().find(|(k, _)| k == kind) {
            Some((_, t)) => t.push(target),
            None => self.unread.push((kind.to_string(), vec![target])),
        }
    }

    fn table_at(&self, name: &str) -> Option<usize> {
        self.tables
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(name))
    }

    /// Drops every partition, with the rules declared on it alone: its rows are rows of
    /// the partitioned table at the top of its chain, which states the columns and keys.
    fn fold_partitions(&mut self) {
        for (child, parent) in std::mem::take(&mut self.attached) {
            match self.table_at(&child) {
                Some(c) => self.tables[c].partition_of = Some(parent),
                None => self.tables.push(Table {
                    name: child,
                    partition_of: Some(parent),
                    ..Table::default()
                }),
            }
        }
        let n = self.tables.len();
        let top = |t: usize| {
            let mut cur = t;
            for _ in 0..n {
                match self.tables[cur]
                    .partition_of
                    .as_deref()
                    .and_then(|p| self.table_at(p))
                {
                    Some(p) if p != t => cur = p,
                    _ => break,
                }
            }
            cur
        };
        let tops: Vec<usize> = (0..n).map(top).collect();
        let mut folded = Vec::new();
        let mut parents: BTreeSet<usize> = BTreeSet::new();
        for (t, &p) in tops.iter().enumerate() {
            if self.tables[t].partition_of.is_none() {
                continue;
            }
            if p == t {
                // Its table is not in the file: nothing to take the columns from.
                let name = self.tables[t].name.clone();
                self.not_read("PARTITION OF a table the file does not create", name);
            } else {
                parents.insert(p);
            }
            folded.push(t);
        }
        if folded.is_empty() {
            return;
        }
        let gone: HashSet<String> = folded
            .iter()
            .map(|&t| entity_name(&self.tables[t].name))
            .collect();
        self.constraints.retain(|c| {
            let ent = c.target.split('.').next().unwrap_or(&c.target);
            !gone.contains(ent)
        });
        let mut i = 0;
        self.tables.retain(|_| {
            i += 1;
            !folded.contains(&(i - 1))
        });
        tracing::info!(
            partitions = folded.len(),
            tables = parents.len(),
            "folded {} partition(s) into {} partitioned table(s)",
            folded.len(),
            parents.len()
        );
    }
}

/// Splits `toks` (inside one pair of parentheses) at top-level commas.
fn split_commas(toks: &[Tok]) -> Vec<&[Tok]> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (i, t) in toks.iter().enumerate() {
        match t {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => depth -= 1,
            Tok::Punct(',') if depth == 0 => {
                out.push(&toks[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < toks.len() {
        out.push(&toks[start..]);
    }
    out
}

/// The tokens inside the parentheses that open at `open`, and the index after them.
fn group(toks: &[Tok], open: usize) -> Option<(&[Tok], usize)> {
    if toks.get(open) != Some(&Tok::Punct('(')) {
        return None;
    }
    let mut depth = 0;
    for (i, t) in toks.iter().enumerate().skip(open) {
        match t {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => {
                depth -= 1;
                if depth == 0 {
                    return Some((&toks[open + 1..i], i + 1));
                }
            }
            _ => {}
        }
    }
    None
}

fn idents(toks: &[Tok]) -> Vec<String> {
    toks.iter().filter_map(Tok::ident).collect()
}

/// A dotted name (`public.person`) starting at `at`: its last part and the index after it.
fn qualified(toks: &[Tok], mut at: usize) -> Option<(String, usize)> {
    let mut name = toks.get(at)?.ident()?;
    at += 1;
    while toks.get(at) == Some(&Tok::Punct('.')) {
        name = toks.get(at + 1)?.ident()?;
        at += 2;
    }
    Some((name, at))
}

fn strings(toks: &[Tok]) -> Vec<String> {
    toks.iter()
        .filter_map(|t| match t {
            Tok::Str(s) => Some(s.clone()),
            Tok::Word(w) if w.chars().all(|c| c.is_ascii_digit() || c == '.') => Some(w.clone()),
            _ => None,
        })
        .collect()
}

fn find_kw(toks: &[Tok], kw: &str) -> Option<usize> {
    toks.iter().position(|t| t.is_kw(kw))
}

impl Reader {
    fn statement(&mut self, st: &[Tok]) {
        let Some(first) = st.first() else { return };
        let words: Vec<String> = st
            .iter()
            .take(6)
            .filter_map(|t| match t {
                Tok::Word(w) => Some(w.to_ascii_uppercase()),
                _ => None,
            })
            .collect();
        if first.is_kw("CREATE") {
            let Some(at) = st.iter().position(|t| {
                [
                    "TABLE",
                    "TYPE",
                    "TRIGGER",
                    "VIEW",
                    "FUNCTION",
                    "PROCEDURE",
                    "INDEX",
                    "SEQUENCE",
                    "DOMAIN",
                    "SCHEMA",
                    "EXTENSION",
                    "RULE",
                    "POLICY",
                ]
                .iter()
                .any(|k| t.is_kw(k))
            }) else {
                self.not_read("CREATE statement", words.join(" "));
                return;
            };
            let kind = match &st[at] {
                Tok::Word(w) => w.to_ascii_uppercase(),
                _ => unreachable!(),
            };
            let mut name_at = at + 1;
            if st.get(name_at).is_some_and(|t| t.is_kw("IF")) {
                name_at += 3;
            }
            let name = qualified(st, name_at).map(|(n, _)| n).unwrap_or_default();
            match kind.as_str() {
                "TABLE" => self.create_table(st, name_at),
                "TYPE" => {
                    // CREATE TYPE status AS ENUM ('a', 'b')
                    if let Some(e) = find_kw(st, "ENUM") {
                        if let Some((g, _)) = group(st, e + 1) {
                            self.enum_types
                                .insert(name.to_ascii_lowercase(), strings(g));
                            return;
                        }
                    }
                    self.not_read("CREATE TYPE", name);
                }
                "INDEX" if words.iter().any(|w| w == "UNIQUE") => {
                    // CREATE UNIQUE INDEX i ON t (col)
                    if let Some(on) = find_kw(st, "ON") {
                        if let Some((t, after)) = qualified(st, on + 1) {
                            if let Some((cols, _)) = group(st, after) {
                                let cols = idents(cols);
                                self.unique(&t, &cols);
                                return;
                            }
                        }
                    }
                    self.not_read("CREATE UNIQUE INDEX", name);
                }
                "INDEX" | "SEQUENCE" | "SCHEMA" | "EXTENSION" => {}
                other => self.not_read(&format!("CREATE {other}"), name),
            }
        } else if first.is_kw("ALTER") && st.get(1).is_some_and(|t| t.is_kw("TABLE")) {
            let mut at = 2;
            while st
                .get(at)
                .is_some_and(|t| t.is_kw("ONLY") || t.is_kw("IF") || t.is_kw("EXISTS"))
            {
                at += 1;
            }
            let Some((table, after)) = qualified(st, at) else {
                return;
            };
            // pg_dump: `ALTER TABLE ONLY p ATTACH PARTITION c FOR VALUES ...`.
            if st
                .get(after)
                .is_some_and(|t| t.is_kw("ATTACH") || t.is_kw("DETACH"))
                && st.get(after + 1).is_some_and(|t| t.is_kw("PARTITION"))
            {
                if st[after].is_kw("ATTACH") {
                    if let Some((child, _)) = qualified(st, after + 2) {
                        self.attached.push((child, table));
                    }
                }
                return;
            }
            let Some(t) = self.table_at(&table) else {
                self.not_read("ALTER TABLE on an unknown table", table);
                return;
            };
            for action in split_commas(&st[after..]) {
                if action.first().is_some_and(|a| a.is_kw("ADD")) {
                    let mut body = &action[1..];
                    if body.first().is_some_and(|a| a.is_kw("COLUMN")) {
                        body = &body[1..];
                    }
                    self.table_element(t, body);
                } else if action.first().is_some_and(|a| a.is_kw("OWNER")) {
                } else {
                    self.not_read(
                        "ALTER TABLE",
                        format!("{table} {}", idents(action).join(" ")),
                    );
                }
            }
        } else if first.is_kw("COMMENT") && st.get(1).is_some_and(|t| t.is_kw("ON")) {
            let text = st.iter().rev().find_map(|t| match t {
                Tok::Str(s) => Some(s.clone()),
                _ => None,
            });
            let names: Vec<String> = st[3..]
                .iter()
                .take_while(|t| !t.is_kw("IS"))
                .filter_map(Tok::ident)
                .collect();
            let is_column = st.get(2).is_some_and(|t| t.is_kw("COLUMN"));
            let (table, column) = if is_column && names.len() >= 2 {
                (
                    names[names.len() - 2].clone(),
                    Some(names[names.len() - 1].clone()),
                )
            } else {
                (names.last().cloned().unwrap_or_default(), None)
            };
            if let Some(i) = self.table_at(&table) {
                match column {
                    Some(c) => {
                        if let Some((_, p)) =
                            self.tables[i].columns.iter_mut().find(|(n, _)| *n == c)
                        {
                            p.description = text;
                        }
                    }
                    None => self.tables[i].description = text,
                }
            }
        } else if [
            "INSERT", "COPY", "SET", "BEGIN", "COMMIT", "DROP", "PRAGMA", "USE", "START", "GRANT",
            "REVOKE",
        ]
        .iter()
        .any(|k| first.is_kw(k))
        {
            // Data, session settings and permissions say nothing about the schema.
        } else {
            self.not_read("SQL statement", words.join(" "));
        }
    }

    fn unique(&mut self, table: &str, cols: &[String]) {
        let Some(t) = self.table_at(table) else {
            return;
        };
        let ent = entity_name(&self.tables[t].name);
        match cols.len() {
            0 => self.not_read("UNIQUE without columns", ent),
            1 => self.constraints.push(SchemaConstraint {
                kind: "unique".into(),
                target: format!("{ent}.{}", cols[0]),
                params: serde_json::Value::Null,
            }),
            // One rule over the columns together, not one per column.
            _ => self.constraints.push(SchemaConstraint {
                kind: "unique".into(),
                target: ent,
                params: serde_json::json!({ "properties": cols }),
            }),
        }
    }

    fn create_table(&mut self, st: &[Tok], name_at: usize) {
        let Some((name, after)) = qualified(st, name_at) else {
            return;
        };
        // `CREATE TABLE c PARTITION OF p [(...)] FOR VALUES ... | DEFAULT [PARTITION BY ...]`
        if st.get(after).is_some_and(|t| t.is_kw("PARTITION"))
            && st.get(after + 1).is_some_and(|t| t.is_kw("OF"))
        {
            if let Some((parent, _)) = qualified(st, after + 2) {
                self.tables.push(Table {
                    name,
                    partition_of: Some(parent),
                    ..Table::default()
                });
            }
            return;
        }
        let Some((body, end)) = group(st, after) else {
            // CREATE TABLE x AS SELECT ...
            self.not_read("CREATE TABLE AS", name);
            return;
        };
        let mut t = Table {
            name: name.clone(),
            partition_key: partition_by(&st[end..]),
            ..Table::default()
        };
        if let Some(i) = st[end..].iter().position(|x| x.is_kw("INHERITS")) {
            if let Some((g, _)) = group(st, end + i + 1) {
                let parents = idents(g);
                t.parent = parents.first().cloned();
                if parents.len() > 1 {
                    self.not_read("INHERITS from more than one table", name.clone());
                }
            }
        }
        self.tables.push(t);
        let at = self.tables.len() - 1;
        for el in split_commas(body) {
            self.table_element(at, el);
        }
    }

    /// One column or table constraint of table `t`.
    fn table_element(&mut self, t: usize, el: &[Tok]) {
        let Some(first) = el.first() else { return };
        let table = self.tables[t].name.clone();
        let ent = entity_name(&table);
        let mut el = el;
        let mut constraint_name = None;
        if first.is_kw("CONSTRAINT") {
            constraint_name = el.get(1).and_then(Tok::ident);
            el = &el[2.min(el.len())..];
        }
        let Some(first) = el.first() else { return };
        if first.is_kw("PRIMARY") {
            if let Some((g, _)) = group(el, 2) {
                self.tables[t].keys = idents(g);
            }
            return;
        }
        if first.is_kw("FOREIGN") {
            let cols = group(el, 2).map(|(g, _)| idents(g)).unwrap_or_default();
            if let Some(r) = find_kw(el, "REFERENCES") {
                if let Some((target, after)) = qualified(el, r + 1) {
                    let target_cols = group(el, after).map(|(g, _)| idents(g)).unwrap_or_default();
                    match cols.len() {
                        0 => self.not_read("FOREIGN KEY without columns", ent.clone()),
                        1 => self.tables[t].fks.push((cols[0].clone(), target)),
                        _ if !target_cols.is_empty() && target_cols.len() != cols.len() => self
                            .not_read(
                                "FOREIGN KEY with column lists of different lengths",
                                format!(
                                    "{ent}({}) -> {target}({})",
                                    cols.join(", "),
                                    target_cols.join(", ")
                                ),
                            ),
                        _ => self.tables[t].composite_fks.push(CompositeFk {
                            name: constraint_name,
                            cols,
                            target,
                            target_cols,
                        }),
                    }
                }
                self.ref_actions(&ent, el);
            }
            return;
        }
        if first.is_kw("UNIQUE") {
            let g = group(el, 1)
                .or_else(|| group(el, 2))
                .map(|(g, _)| idents(g));
            self.unique(&table, &g.unwrap_or_default());
            return;
        }
        if first.is_kw("CHECK") {
            if let Some((g, _)) = group(el, 1) {
                self.check(t, None, g);
            }
            return;
        }
        if ["KEY", "INDEX", "FULLTEXT", "SPATIAL", "EXCLUDE", "LIKE"]
            .iter()
            .any(|k| first.is_kw(k))
        {
            if first.is_kw("EXCLUDE") {
                self.not_read("EXCLUDE constraint", ent);
            }
            return;
        }
        // A column: name type [(args)] [constraints...]
        let Some(col) = first.ident() else { return };
        let mut i = 1;
        let mut type_words = Vec::new();
        while let Some(Tok::Word(w)) = el.get(i) {
            if [
                "PRIMARY",
                "NOT",
                "NULL",
                "UNIQUE",
                "DEFAULT",
                "REFERENCES",
                "CHECK",
                "CONSTRAINT",
                "COLLATE",
                "GENERATED",
                "AUTO_INCREMENT",
                "AUTOINCREMENT",
                "COMMENT",
                "ON",
                "IDENTITY",
            ]
            .iter()
            .any(|k| w.eq_ignore_ascii_case(k))
            {
                break;
            }
            type_words.push(w.clone());
            i += 1;
            if let Some((_, after)) = group(el, i) {
                // VARCHAR(80), ENUM('a','b'), NUMERIC(10, 2)
                if type_words
                    .last()
                    .is_some_and(|w| w.eq_ignore_ascii_case("ENUM"))
                {
                    let (g, _) = group(el, i).unwrap();
                    let vals = strings(g);
                    type_words.push(format!("__enum:{}", vals.join("\u{1f}")));
                }
                i = after;
            }
        }
        let mut def = PropertyDef {
            prop_type: sql_type(&type_words).to_string(),
            required: false,
            description: None,
            enum_values: None,
            unit: None,
            aliases: Vec::new(),
        };
        if let Some(e) = type_words.iter().find_map(|w| w.strip_prefix("__enum:")) {
            def.enum_values = Some(e.split('\u{1f}').map(str::to_string).collect());
        } else if let Some(vals) = type_words
            .first()
            .and_then(|w| self.enum_types.get(&w.to_ascii_lowercase()))
        {
            def.enum_values = Some(vals.clone());
        }
        let rest = &el[i.min(el.len())..];
        let mut is_fk = false;
        let mut j = 0;
        while j < rest.len() {
            let tk = &rest[j];
            if tk.is_kw("PRIMARY") {
                self.tables[t].keys = vec![col.clone()];
            } else if tk.is_kw("NOT") && rest.get(j + 1).is_some_and(|n| n.is_kw("NULL")) {
                self.constraints.push(SchemaConstraint {
                    kind: "required".into(),
                    target: format!("{ent}.{col}"),
                    params: serde_json::Value::Null,
                });
                j += 1;
            } else if tk.is_kw("UNIQUE") {
                self.constraints.push(SchemaConstraint {
                    kind: "unique".into(),
                    target: format!("{ent}.{col}"),
                    params: serde_json::Value::Null,
                });
            } else if tk.is_kw("REFERENCES") {
                if let Some((target, _)) = qualified(rest, j + 1) {
                    self.tables[t].fks.push((col.clone(), target));
                    is_fk = true;
                }
                self.ref_actions(&ent, &rest[j..]);
            } else if tk.is_kw("CHECK") {
                if let Some((g, after)) = group(rest, j + 1) {
                    self.check(t, Some(&col), g);
                    j = after;
                    continue;
                }
            } else if tk.is_kw("GENERATED") && rest.iter().any(|x| x.is_kw("STORED")) {
                self.not_read("generated column", format!("{ent}.{col}"));
            }
            j += 1;
        }
        if !is_fk {
            self.tables[t].columns.push((col, def));
        }
    }

    /// `ON DELETE CASCADE` and the like: behaviour, not schema.
    fn ref_actions(&mut self, ent: &str, toks: &[Tok]) {
        for (k, w) in toks.windows(2).enumerate() {
            if w[0].is_kw("ON") && (w[1].is_kw("DELETE") || w[1].is_kw("UPDATE")) {
                let action = idents(&toks[k + 2..(k + 4).min(toks.len())]).join(" ");
                self.not_read(
                    "foreign key action",
                    format!("{ent} ON {} {action}", idents(&w[1..]).join("")),
                );
            }
        }
    }

    /// `CHECK (col IN ('a', 'b'))` -> enum; anything else is reported.
    fn check(&mut self, t: usize, col: Option<&str>, g: &[Tok]) {
        let ent = entity_name(&self.tables[t].name);
        if let (Some(c), Some(Tok::Word(w)), Some((vals, end))) =
            (g.first().and_then(Tok::ident), g.get(1), group(g, 2))
        {
            if w.eq_ignore_ascii_case("IN") && end == g.len() && col.is_none_or(|x| x == c) {
                let vals = strings(vals);
                // The column may come later in the table body; apply once all are read.
                self.tables[t]
                    .columns
                    .iter_mut()
                    .filter(|(n, _)| *n == c)
                    .for_each(|(_, p)| p.enum_values = Some(vals.clone()));
                if !self.tables[t].columns.iter().any(|(n, _)| *n == c) {
                    self.pending_enums.push((t, c, vals));
                }
                return;
            }
        }
        // `col >= 0`, `col <= 10`, `col BETWEEN 1 AND 5` -> a `range` constraint.
        let text = render(g);
        if let Some((c, min, max)) = range_check(g) {
            if col.is_none_or(|x| x == c) {
                let num = |x: f64| {
                    if x.fract() == 0.0 && x.abs() < 1e15 {
                        serde_json::json!(x as i64)
                    } else {
                        serde_json::json!(x)
                    }
                };
                let mut params = serde_json::json!({});
                if let Some(m) = min {
                    params["min"] = num(m);
                }
                if let Some(m) = max {
                    params["max"] = num(m);
                }
                self.constraints.push(SchemaConstraint {
                    kind: "range".into(),
                    target: format!("{ent}.{c}"),
                    params,
                });
                return;
            }
        }
        self.not_read("CHECK constraint", format!("{ent}: {text}"));
    }
}

/// The key parts of `PARTITION BY [LINEAR] RANGE|LIST|HASH|KEY [COLUMNS] (...)` in the
/// tokens after a table body: a plain column by name, anything else as its SQL text.
fn partition_by(toks: &[Tok]) -> Option<Vec<String>> {
    let at = toks
        .windows(2)
        .position(|w| w[0].is_kw("PARTITION") && w[1].is_kw("BY"))?;
    let mut i = at + 2;
    if toks.get(i).is_some_and(|t| t.is_kw("LINEAR")) {
        i += 1;
    }
    if !["RANGE", "LIST", "HASH", "KEY"]
        .iter()
        .any(|k| toks.get(i).is_some_and(|t| t.is_kw(k)))
    {
        return None;
    }
    i += 1;
    if toks.get(i).is_some_and(|t| t.is_kw("COLUMNS")) {
        i += 1;
    }
    let (g, _) = group(toks, i)?;
    Some(
        split_commas(g)
            .into_iter()
            .filter(|p| !p.is_empty())
            .map(|p| match p {
                [one] => one.ident().unwrap_or_else(|| render(p)),
                _ => render(p),
            })
            .collect(),
    )
}

/// SQL tokens as text: words spaced, operators such as `>=` kept together.
fn render(g: &[Tok]) -> String {
    let mut out = String::new();
    let mut prev_punct = true;
    for t in g {
        let (s, punct) = match t {
            Tok::Word(w) | Tok::Ident(w) => (w.clone(), false),
            Tok::Str(s) => (format!("'{s}'"), false),
            Tok::Punct(p) => (p.to_string(), true),
        };
        let tight =
            (punct && prev_punct) || matches!(s.as_str(), "(" | ")" | ",") || out.ends_with('(');
        if !out.is_empty() && !tight {
            out.push(' ');
        }
        out.push_str(&s);
        prev_punct = punct;
    }
    out
}

/// `col >= n`, `col <= n`, `col BETWEEN a AND b`: (column, min, max).
fn range_check(g: &[Tok]) -> Option<(String, Option<f64>, Option<f64>)> {
    let col = g.first()?.ident()?;
    let num = |toks: &[Tok]| -> Option<f64> {
        let s: String = toks
            .iter()
            .map(|t| match t {
                Tok::Word(w) => w.clone(),
                Tok::Punct(p) => p.to_string(),
                _ => "x".into(),
            })
            .collect();
        s.parse().ok()
    };
    if g.get(1).is_some_and(|t| t.is_kw("BETWEEN")) {
        let and = g.iter().position(|t| t.is_kw("AND"))?;
        return Some((col, Some(num(&g[2..and])?), Some(num(&g[and + 1..])?)));
    }
    match (g.get(1), g.get(2)) {
        (Some(Tok::Punct('>')), Some(Tok::Punct('='))) => Some((col, Some(num(&g[3..])?), None)),
        (Some(Tok::Punct('<')), Some(Tok::Punct('='))) => Some((col, None, Some(num(&g[3..])?))),
        _ => None,
    }
}

/// Reads SQL DDL into a schema plus one warning per kind of DDL it could not turn into schema.
pub fn schema_from_sql_with_warnings(text: &str) -> Result<(OntologySchema, Vec<String>), String> {
    let toks = lex(&without_copy_data(text))?;
    let mut r = Reader {
        tables: Vec::new(),
        enum_types: BTreeMap::new(),
        constraints: Vec::new(),
        unread: Vec::new(),
        pending_enums: Vec::new(),
        attached: Vec::new(),
    };
    // Statements end at `;` outside parentheses; a trigger or function body between
    // `BEGIN ... END` or `$$ ... $$` stays in one statement.
    let mut start = 0;
    let mut depth = 0i32;
    let mut in_block = 0i32;
    let mut dollar = false;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => depth -= 1,
            Tok::Word(w) if w.starts_with('$') && w.ends_with('$') => dollar = !dollar,
            Tok::Word(w)
                if w.eq_ignore_ascii_case("BEGIN")
                    && toks[start..i].iter().any(|x| {
                        x.is_kw("TRIGGER") || x.is_kw("FUNCTION") || x.is_kw("PROCEDURE")
                    }) =>
            {
                in_block += 1
            }
            Tok::Word(w) if w.eq_ignore_ascii_case("END") && in_block > 0 => in_block -= 1,
            Tok::Punct(';') if depth == 0 && in_block == 0 && !dollar => {
                r.statement(&toks[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < toks.len() {
        r.statement(&toks[start..]);
    }
    let pending = std::mem::take(&mut r.pending_enums);
    for (t, c, vals) in pending {
        if let Some((_, p)) = r.tables[t].columns.iter_mut().find(|(n, _)| *n == c) {
            p.enum_values = Some(vals);
        }
    }
    r.fold_partitions();
    if r.tables.is_empty() {
        return Err("the SQL file has no CREATE TABLE".into());
    }
    let names: Vec<String> = r.tables.iter().map(|t| entity_name(&t.name)).collect();
    let mut entity_types: Vec<EntityTypeDef> = Vec::new();
    let mut relation_types: Vec<RelationTypeDef> = Vec::new();
    let mut used_rel_names: HashSet<String> = HashSet::new();
    let mut fk_rel_names: HashMap<(String, String), String> = HashMap::new();
    let mut composite_rels: HashSet<String> = HashSet::new();
    let mut late_unread: Vec<(&str, String)> = Vec::new();
    for t in &r.tables {
        let ent = entity_name(&t.name);
        // A foreign key column is the relation, not a property (unless it is a key).
        let mut properties: BTreeMap<String, PropertyDef> = t
            .columns
            .iter()
            .filter(|(c, _)| {
                t.keys.contains(c)
                    || !(t.fks.iter().any(|(f, _)| f == c)
                        || t.composite_fks.iter().any(|k| k.cols.contains(c)))
            })
            .cloned()
            .collect();
        let mut keys = t.keys.clone();
        // A key column that is a foreign key names the entity by its link; keep it as a
        // property so the key still resolves.
        for k in &keys {
            if !properties.contains_key(k) {
                properties.insert(
                    k.clone(),
                    PropertyDef {
                        prop_type: "string".into(),
                        required: false,
                        description: None,
                        enum_values: None,
                        unit: None,
                        aliases: Vec::new(),
                    },
                );
            }
        }
        if keys.is_empty() && t.parent.is_none() && properties.contains_key("name") {
            keys.push("name".into());
        }
        let parent = t
            .parent
            .as_ref()
            .and_then(|p| r.tables.iter().find(|x| x.name.eq_ignore_ascii_case(p)))
            .map(|p| entity_name(&p.name));
        // Written once, like `owl:disjointWith`: each child names the siblings before it.
        let disjoint_with: Vec<String> = match &t.parent {
            Some(p) => r
                .tables
                .iter()
                .take_while(|o| o.name != t.name)
                .filter(|o| {
                    o.parent
                        .as_deref()
                        .is_some_and(|q| q.eq_ignore_ascii_case(p))
                })
                .map(|o| entity_name(&o.name))
                .collect(),
            None => Vec::new(),
        };
        entity_types.push(EntityTypeDef {
            name: ent.clone(),
            description: t.description.clone(),
            properties,
            keys,
            synonyms: Vec::new(),
            iri: None,
            iri_source: None,
            same_as: Vec::new(),
            subclass_of: parent,
            disjoint_with,
            partition_key: match &t.partition_key {
                // MySQL `PARTITION BY KEY ()` partitions by the primary key.
                Some(k) if k.is_empty() => t.keys.clone(),
                Some(k) => k.clone(),
                None => Vec::new(),
            },
            implied_name: false,
            related_synonyms: Vec::new(),
            broad_synonyms: Vec::new(),
            narrow_synonyms: Vec::new(),
            label: None,
        });
        for (col, target) in &t.fks {
            let target_ent = r
                .tables
                .iter()
                .find(|x| x.name.eq_ignore_ascii_case(target))
                .map(|x| entity_name(&x.name))
                .or_else(|| {
                    let candidate = entity_name(target);
                    names
                        .iter()
                        .find(|n| n.eq_ignore_ascii_case(&candidate))
                        .cloned()
                });
            let target_name = match target_ent {
                Some(t) => t,
                None => {
                    debug_unknown(&ent, col, target);
                    "*".into()
                }
            };
            let base_rel = relation_name(col);
            let mut rel_name = base_rel.clone();
            if !used_rel_names.insert(rel_name.clone()) {
                let prefixed = format!("{}_{}", relation_name(&t.name), base_rel);
                rel_name = prefixed.clone();
                let mut n = 2usize;
                while !used_rel_names.insert(rel_name.clone()) {
                    rel_name = format!("{prefixed}_{n}");
                    n += 1;
                }
            }
            fk_rel_names.insert((ent.clone(), col.clone()), rel_name.clone());
            relation_types.push(RelationTypeDef {
                aliases: Vec::new(),
                roles: Default::default(),
                name: rel_name,
                description: None,
                source: ent.clone(),
                target: target_name,
                properties: BTreeMap::new(),
                cardinality: Some("many_to_one".into()),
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
        }
        // One relation type per multi-column key: one join on every pair.
        for fk in &t.composite_fks {
            let target_table = r
                .tables
                .iter()
                .find(|x| x.name.eq_ignore_ascii_case(&fk.target));
            let target_name = match target_table {
                Some(x) => entity_name(&x.name),
                None => {
                    debug_unknown(&ent, &fk.cols.join(", "), &fk.target);
                    "*".into()
                }
            };
            let target_cols = if fk.target_cols.is_empty() {
                target_table.map(|x| x.keys.clone()).unwrap_or_default()
            } else {
                fk.target_cols.clone()
            };
            let label = format!("{ent}({}) -> {}", fk.cols.join(", "), fk.target);
            if target_cols.len() != fk.cols.len() {
                late_unread.push((
                    "FOREIGN KEY whose referenced table has no PRIMARY KEY of that many columns",
                    label,
                ));
                continue;
            }
            let base_rel = upper_snake(fk.name.as_deref().unwrap_or(&fk.target));
            let mut rel_name = base_rel.clone();
            if !used_rel_names.insert(rel_name.clone()) {
                let prefixed = format!("{}_{}", relation_name(&t.name), base_rel);
                rel_name = prefixed.clone();
                let mut n = 2usize;
                while !used_rel_names.insert(rel_name.clone()) {
                    rel_name = format!("{prefixed}_{n}");
                    n += 1;
                }
            }
            for col in &fk.cols {
                fk_rel_names
                    .entry((ent.clone(), col.clone()))
                    .or_insert_with(|| rel_name.clone());
            }
            composite_rels.insert(rel_name.clone());
            let key_columns: Vec<KeyColumn> = fk
                .cols
                .iter()
                .zip(&target_cols)
                .map(|(s, d)| KeyColumn {
                    source: s.clone(),
                    target: d.clone(),
                })
                .collect();
            let key_name = super::key_name(
                &t.name,
                target_table.map_or(fk.target.as_str(), |x| x.name.as_str()),
                &key_columns,
            );
            tracing::debug!(relation = %rel_name, key = %key_name, "composite foreign key read as one relation");
            relation_types.push(RelationTypeDef {
                aliases: Vec::new(),
                roles: Default::default(),
                name: rel_name,
                description: None,
                source: ent.clone(),
                target: target_name,
                properties: BTreeMap::new(),
                cardinality: Some("many_to_one".into()),
                iri: None,
                iri_source: None,
                same_as: Vec::new(),
                subclass_of: None,
                disjoint_with: Vec::new(),
                key_columns,
                key_name: Some(key_name),
                label: None,
                separator: None,
            });
        }
    }
    for (kind, target) in late_unread {
        r.not_read(kind, target);
    }
    required_links_to_counts(&mut r.constraints, &relation_types, |ent, col| {
        fk_rel_names
            .get(&(ent.to_string(), col.to_string()))
            .cloned()
    });
    // Each NOT NULL column of one key says the same "at least one link": keep it once.
    if !composite_rels.is_empty() {
        let mut seen: Vec<SchemaConstraint> = Vec::new();
        r.constraints.retain(|c| {
            let on_key = c.kind == "relation_count"
                && c.params["relation"]
                    .as_str()
                    .is_some_and(|n| composite_rels.contains(n));
            if !on_key {
                return true;
            }
            if seen.contains(c) {
                return false;
            }
            seen.push(c.clone());
            true
        });
    }
    let mut warnings = r
        .unread
        .into_iter()
        .map(|(kind, targets)| {
            format!(
                "SQL DDL schema: {kind} not read ({}): {}",
                targets.len(),
                targets.join("; ")
            )
        })
        .collect::<Vec<_>>();
    warnings.extend(detect_table_family_warnings(&r.tables));
    tracing::info!(
        tables = entity_types.len(),
        relations = relation_types.len(),
        constraints = r.constraints.len(),
        not_read = warnings.len(),
        "schema read from SQL DDL"
    );
    Ok((
        OntologySchema {
            entity_types,
            relation_types,
            constraints: r.constraints,
            saved_queries: Vec::new(),
        },
        warnings,
    ))
}

/// A `required` constraint on a column or property that is a relation means "at least
/// one such link": rewritten as `relation_count` with `min: 1`.
pub(crate) fn required_links_to_counts(
    constraints: &mut [SchemaConstraint],
    relations: &[RelationTypeDef],
    link_of: impl Fn(&str, &str) -> Option<String>,
) {
    for c in constraints.iter_mut().filter(|c| c.kind == "required") {
        let Some((ent, prop)) = c.target.split_once('.') else {
            continue;
        };
        let Some(rel) = link_of(ent, prop) else {
            continue;
        };
        if relations.iter().any(|r| r.name == rel && r.source == ent) {
            *c = SchemaConstraint {
                kind: "relation_count".into(),
                target: ent.to_string(),
                params: serde_json::json!({ "relation": rel, "min": 1 }),
            };
        }
    }
}

fn debug_unknown(ent: &str, col: &str, target: &str) {
    tracing::debug!(
        entity = ent,
        column = col,
        target,
        "foreign key to a table the file does not create"
    );
}

const FAMILY_COL_JACCARD_THRESHOLD: f64 = 0.8;
const FAMILY_FK_JACCARD_THRESHOLD: f64 = 0.5;
const FAMILY_MIN_PAIR_EVIDENCE: usize = 3;

fn is_history_token(tok: &str) -> bool {
    matches!(tok, "hist" | "history")
}

/// Columns any lookup table has, whatever it lists. `customer_type` and `product_type`,
/// both `(id, code, name)`, are two lookups of one design, not two copies of one table.
const GENERIC_COLUMNS: &[&str] = &[
    "id",
    "key",
    "uuid",
    "code",
    "name",
    "label",
    "title",
    "value",
    "description",
    "desc",
    "descr",
    "note",
    "notes",
    "comment",
    "comments",
    "abbreviation",
    "short_name",
    "long_name",
    "display_name",
    "sort",
    "sort_order",
    "display_order",
    "ordinal",
    "position",
    "seq",
    "status",
    "state",
    "type",
    "active",
    "is_active",
    "enabled",
    "is_enabled",
    "is_default",
    "deleted",
    "is_deleted",
    "valid_from",
    "valid_to",
    "created",
    "created_at",
    "created_on",
    "created_by",
    "created_date",
    "create_date",
    "updated",
    "updated_at",
    "updated_on",
    "updated_by",
    "updated_date",
    "update_date",
    "modified_at",
    "modified_by",
    "deleted_at",
    "version",
];

/// Prefixes that say "another copy" by themselves (`v2_`, `old_`, `stg_`). Between two of
/// them equal columns are evidence enough; between two business words (`customer_`,
/// `product_`) the tables have to show what they hold.
fn is_copy_prefix(prefix: &str) -> bool {
    const WORDS: &[&str] = &[
        "old", "new", "legacy", "prev", "previous", "current", "stg", "staging", "raw", "dev",
        "qa", "uat", "prd", "prod", "bak", "bkp", "backup", "tmp", "temp", "archive", "mig",
        "copy",
    ];
    let digits = prefix.strip_prefix('v').unwrap_or(prefix);
    WORDS.contains(&prefix) || (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether a column spells out the prefix of the other family: `product_type_id` in
/// `customer_orders` means `product_type`, whatever its own family has of that name.
fn names_family(column: &str, prefix: &str) -> bool {
    column
        .to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|token| token == prefix)
}

/// The twins of one prefix pair that share a column saying what they hold. Lookup columns
/// do not, nor does a column that more than half of three or more twins have (`parent_id`,
/// `use_yn`): that is the house style of a set of tables, not the content of one.
fn telling_twins(
    (p1, p2): &(String, String),
    twins: &BTreeMap<String, (usize, usize)>,
    col_sets: &[HashSet<String>],
) -> BTreeSet<String> {
    if is_copy_prefix(p1) && is_copy_prefix(p2) {
        return twins.keys().cloned().collect();
    }
    let shared: Vec<(&String, Vec<&str>)> = twins
        .iter()
        .map(|(base, (a, b))| {
            // `type_code` in a `type` table is its `code`.
            let own = format!("{base}_");
            let columns: BTreeSet<&str> = col_sets[*a]
                .intersection(&col_sets[*b])
                .map(|c| c.strip_prefix(&own).unwrap_or(c))
                .filter(|c| !GENERIC_COLUMNS.contains(c))
                .collect();
            (base, columns.into_iter().collect())
        })
        .collect();
    let mut spread: HashMap<&str, usize> = HashMap::new();
    for column in shared.iter().flat_map(|(_, columns)| columns) {
        *spread.entry(column).or_default() += 1;
    }
    let house_style = |c: &str| twins.len() > 2 && spread[c] * 2 > twins.len();
    shared
        .iter()
        .filter(|(_, columns)| columns.iter().any(|c| !house_style(c)))
        .map(|(base, _)| (*base).clone())
        .collect()
}

/// Splits a SQL table name on `_` into `(prefix, base)` in lowercase, returning `None`
/// if there is no underscore, either side is empty, or any `_`-separated token is a
/// history marker (`hist` / `history`).
fn split_table_family(name: &str) -> Option<(String, String)> {
    let lower = name.to_ascii_lowercase();
    if lower.split('_').any(is_history_token) {
        return None;
    }
    let (prefix, base) = lower.split_once('_')?;
    if prefix.is_empty() || base.is_empty() {
        return None;
    }
    Some((prefix.to_string(), base.to_string()))
}

fn jaccard_set<T: Eq + std::hash::Hash>(a: &HashSet<T>, b: &HashSet<T>) -> f64 {
    let union = a.union(b).count();
    if union == 0 {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    inter as f64 / union as f64
}

/// Detects parallel prefix table families (e.g. `v1_*` vs `v2_*`, `old_*` vs `new_*`)
/// ported from `auto-ontology-mcp`'s `detect_table_families`, and returns non-destructive
/// warnings for detected families and any declared `FOREIGN KEY` crossing between
/// competing parallel families.
fn detect_table_family_warnings(tables: &[Table]) -> Vec<String> {
    // Full column sets (including inline FK columns) and prefix-stripped FK signatures per table.
    let mut table_prefix: HashMap<String, String> = HashMap::new();
    let mut by_base: BTreeMap<String, Vec<(String, usize)>> = BTreeMap::new();
    let mut col_sets: Vec<HashSet<String>> = Vec::with_capacity(tables.len());
    let mut fk_sigs: Vec<HashSet<(String, String)>> = Vec::with_capacity(tables.len());

    for (idx, t) in tables.iter().enumerate() {
        let cols: HashSet<String> = t
            .columns
            .iter()
            .map(|(c, _)| c.to_ascii_lowercase())
            .chain(t.fks.iter().map(|(c, _)| c.to_ascii_lowercase()))
            .collect();
        col_sets.push(cols);

        let split = split_table_family(&t.name);
        let prefix_with_sep = split.as_ref().map(|(p, _)| format!("{p}_"));
        let sigs: HashSet<(String, String)> = t
            .fks
            .iter()
            .map(|(col, target)| {
                let target_lower = target.to_ascii_lowercase();
                let norm_target = prefix_with_sep
                    .as_deref()
                    .and_then(|pfx| target_lower.strip_prefix(pfx))
                    .unwrap_or(&target_lower)
                    .to_string();
                (col.to_ascii_lowercase(), norm_target)
            })
            .collect();
        fk_sigs.push(sigs);

        if let Some((prefix, base)) = split {
            table_prefix.insert(t.name.to_ascii_lowercase(), prefix.clone());
            by_base.entry(base).or_default().push((prefix, idx));
        }
    }

    // Count shared bases with high column or mirrored-FK similarity for each prefix pair.
    let mut pair_bases: BTreeMap<(String, String), BTreeMap<String, (usize, usize)>> =
        BTreeMap::new();
    for (base, entries) in &by_base {
        if entries.len() < 2 {
            continue;
        }
        for i in 0..entries.len() {
            for j in (i + 1)..entries.len() {
                let (ref p1, idx1) = entries[i];
                let (ref p2, idx2) = entries[j];
                if p1 == p2 {
                    continue;
                }
                let col_sim = jaccard_set(&col_sets[idx1], &col_sets[idx2]);
                let fk_sim = jaccard_set(&fk_sigs[idx1], &fk_sigs[idx2]);
                if col_sim >= FAMILY_COL_JACCARD_THRESHOLD || fk_sim >= FAMILY_FK_JACCARD_THRESHOLD
                {
                    let key = if p1 < p2 {
                        (p1.clone(), p2.clone())
                    } else {
                        (p2.clone(), p1.clone())
                    };
                    pair_bases
                        .entry(key)
                        .or_default()
                        .insert(base.clone(), (idx1, idx2));
                }
            }
        }
    }

    let confirmed_pairs: Vec<((String, String), BTreeSet<String>)> = pair_bases
        .into_iter()
        .filter(|(pair, twins)| {
            if twins.len() < FAMILY_MIN_PAIR_EVIDENCE {
                return false;
            }
            let telling = telling_twins(pair, twins, &col_sets);
            // A foreign key both copies have between twins, one of which tells what it holds.
            let mirrored: usize = twins
                .iter()
                .map(|(base, (a, b))| {
                    fk_sigs[*a]
                        .intersection(&fk_sigs[*b])
                        .filter(|(_, target)| {
                            twins.contains_key(target)
                                && (telling.contains(base) || telling.contains(target))
                        })
                        .count()
                })
                .sum();
            let family = telling.len() + mirrored >= FAMILY_MIN_PAIR_EVIDENCE;
            if !family {
                tracing::info!(
                    pairs = twins.len(),
                    "same-named tables share only lookup columns; not a table family"
                );
            }
            family
        })
        .map(|(pair, twins)| (pair, twins.into_keys().collect()))
        .collect();
    if confirmed_pairs.is_empty() {
        return Vec::new();
    }

    // Group confirmed parallel prefixes into connected components so cross-family FK checks
    // only flag FKs between competing parallel families.
    let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for ((p1, p2), _) in &confirmed_pairs {
        adj.entry(p1.clone()).or_default().insert(p2.clone());
        adj.entry(p2.clone()).or_default().insert(p1.clone());
    }
    let mut prefix_component: HashMap<String, usize> = HashMap::new();
    let mut components: Vec<BTreeSet<String>> = Vec::new();
    for start in adj.keys() {
        if prefix_component.contains_key(start) {
            continue;
        }
        let comp_id = components.len();
        let mut comp = BTreeSet::new();
        let mut stack = vec![start.clone()];
        while let Some(cur) = stack.pop() {
            if comp.insert(cur.clone()) {
                prefix_component.insert(cur.clone(), comp_id);
                if let Some(neighbors) = adj.get(&cur) {
                    for n in neighbors {
                        if !comp.contains(n) {
                            stack.push(n.clone());
                        }
                    }
                }
            }
        }
        components.push(comp);
    }

    let mut warnings = Vec::new();
    for comp in &components {
        let prefixes: Vec<&str> = comp.iter().map(String::as_str).collect();
        let mut shared_bases: BTreeSet<&str> = BTreeSet::new();
        for ((p1, p2), bases) in &confirmed_pairs {
            if comp.contains(p1) && comp.contains(p2) {
                for b in bases {
                    shared_bases.insert(b.as_str());
                }
            }
        }
        let bases_list: Vec<&str> = shared_bases.into_iter().collect();
        warnings.push(format!(
            "SQL DDL schema: parallel prefix families detected ({}; {} shared tables: {})",
            prefixes.join(", "),
            bases_list.len(),
            bases_list.join(", ")
        ));
    }

    // Warn on any declared FOREIGN KEY crossing between different parallel prefix families.
    for t in tables {
        let Some(src_prefix) = table_prefix.get(&t.name.to_ascii_lowercase()) else {
            continue;
        };
        let Some(&src_comp) = prefix_component.get(src_prefix) else {
            continue;
        };
        for (col, target) in &t.fks {
            let Some(dst_prefix) = table_prefix.get(&target.to_ascii_lowercase()) else {
                continue;
            };
            let Some(&dst_comp) = prefix_component.get(dst_prefix) else {
                continue;
            };
            if src_comp == dst_comp && src_prefix != dst_prefix && !names_family(col, dst_prefix) {
                warnings.push(format!(
                    "SQL DDL schema: cross-family foreign key {}.{} -> {} ({} -> {})",
                    t.name, col, target, src_prefix, dst_prefix
                ));
            }
        }
    }

    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_tables_keys_foreign_keys_and_enums() {
        let sql = r##"
CREATE TYPE mood AS ENUM ('happy', 'sad');
CREATE TABLE organization (id SERIAL PRIMARY KEY, name VARCHAR(80) NOT NULL UNIQUE);
CREATE TABLE team_member (
  id INTEGER PRIMARY KEY,
  employer_id INTEGER REFERENCES organization(id),
  status TEXT CHECK (status IN ('active', 'gone')),
  mood mood,
  CHECK (id > 0)
);
CREATE TRIGGER t AFTER INSERT ON team_member BEGIN SELECT 1; END;
"##;
        assert!(looks_like_sql(sql));
        let (s, w) = schema_from_sql_with_warnings(sql).unwrap();
        assert_eq!(s.entity_types[1].name, "TeamMember");
        assert_eq!(s.entity_types[1].keys, ["id"]);
        let r = &s.relation_types[0];
        assert_eq!(
            (r.name.as_str(), r.source.as_str(), r.target.as_str()),
            ("EMPLOYER", "TeamMember", "Organization")
        );
        assert_eq!(
            s.entity_types[1].properties["status"]
                .enum_values
                .as_deref(),
            Some(&["active".to_string(), "gone".to_string()][..])
        );
        assert_eq!(
            s.entity_types[1].properties["mood"]
                .enum_values
                .as_ref()
                .unwrap()
                .len(),
            2
        );
        assert!(s
            .constraints
            .iter()
            .any(|c| c.kind == "unique" && c.target == "Organization.name"));
        assert!(
            w.iter().any(|w| w.contains("CREATE TRIGGER not read (1)")),
            "{w:?}"
        );
        assert!(
            w.iter()
                .any(|w| w.contains("CHECK constraint not read (1)")),
            "{w:?}"
        );
    }

    #[test]
    fn detects_parallel_prefix_families_and_cross_family_fk() {
        let sql = r#"
CREATE TABLE v1_customers (id INT PRIMARY KEY, name TEXT NOT NULL, email TEXT);
CREATE TABLE v1_orders (
  id INT PRIMARY KEY,
  customer_id INT REFERENCES v1_customers(id),
  total NUMERIC(10, 2)
);
CREATE TABLE v1_items (
  id INT PRIMARY KEY,
  order_id INT REFERENCES v1_orders(id),
  sku TEXT
);

CREATE TABLE v2_customers (id INT PRIMARY KEY, name TEXT NOT NULL, email TEXT);
CREATE TABLE v2_orders (
  id INT PRIMARY KEY,
  customer_id INT REFERENCES v1_customers(id),
  total NUMERIC(10, 2)
);
CREATE TABLE v2_items (
  id INT PRIMARY KEY,
  order_id INT REFERENCES v2_orders(id),
  sku TEXT
);
"#;
        let (schema, warnings) = schema_from_sql_with_warnings(sql).unwrap();
        schema.validate().unwrap();
        // Existing entity and relation naming is preserved.
        assert!(schema.entity_types.iter().any(|e| e.name == "V1Customers"));
        assert!(schema.entity_types.iter().any(|e| e.name == "V2Orders"));
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("SQL DDL schema: parallel prefix families detected (v1, v2")),
            "expected parallel prefix family warning, got: {warnings:#?}"
        );
        assert!(
            warnings.iter().any(|w| {
                w.contains("SQL DDL schema: cross-family foreign key")
                    && w.contains("v2_orders.customer_id -> v1_customers")
            }),
            "expected cross-family FK warning, got: {warnings:#?}"
        );
    }

    #[test]
    fn history_tables_do_not_trigger_parallel_prefix_family_warnings() {
        let sql = r#"
CREATE TABLE hist_customers (id INT PRIMARY KEY, name TEXT, email TEXT);
CREATE TABLE hist_orders (id INT PRIMARY KEY, customer_id INT REFERENCES hist_customers(id), total NUMERIC);
CREATE TABLE hist_items (id INT PRIMARY KEY, order_id INT REFERENCES hist_orders(id), sku TEXT);

CREATE TABLE history_customers (id INT PRIMARY KEY, name TEXT, email TEXT);
CREATE TABLE history_orders (id INT PRIMARY KEY, customer_id INT REFERENCES history_customers(id), total NUMERIC);
CREATE TABLE history_items (id INT PRIMARY KEY, order_id INT REFERENCES history_orders(id), sku TEXT);

CREATE TABLE customers_hist (id INT PRIMARY KEY, name TEXT, email TEXT);
CREATE TABLE customers_history (id INT PRIMARY KEY, name TEXT, email TEXT);
CREATE TABLE orders_hist (id INT PRIMARY KEY, customer_id INT, total NUMERIC);
CREATE TABLE orders_history (id INT PRIMARY KEY, customer_id INT, total NUMERIC);
CREATE TABLE items_hist (id INT PRIMARY KEY, order_id INT, sku TEXT);
CREATE TABLE items_history (id INT PRIMARY KEY, order_id INT, sku TEXT);
"#;
        let (schema, warnings) = schema_from_sql_with_warnings(sql).unwrap();
        schema.validate().unwrap();
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("parallel prefix families detected")
                    || w.contains("cross-family foreign key")),
            "history tables must not trigger table family warnings: {warnings:#?}"
        );
    }

    fn family_warnings(tables: &[(String, &str)]) -> Vec<String> {
        let sql: String = tables
            .iter()
            .map(|(name, columns)| format!("CREATE TABLE {name} ({columns});\n"))
            .collect();
        let (_, warnings) = schema_from_sql_with_warnings(&sql).unwrap();
        warnings
            .into_iter()
            .filter(|w| w.contains("prefix families") || w.contains("cross-family"))
            .collect()
    }

    fn copies<'a>(prefixes: &[&str], tables: &[(&str, &'a str)]) -> Vec<(String, &'a str)> {
        prefixes
            .iter()
            .flat_map(|p| tables.iter().map(move |(b, c)| (format!("{p}_{b}"), *c)))
            .collect()
    }

    #[test]
    fn lookup_tables_sharing_a_suffix_are_not_a_family() {
        for columns in [
            "id INT PRIMARY KEY, code TEXT, name TEXT",
            "id INT PRIMARY KEY, code TEXT, name TEXT, description TEXT, sort_order INT, is_active INT, created_at DATE, updated_at DATE",
            "id INT PRIMARY KEY, code TEXT, name TEXT, parent_id INT, level INT",
            "id INT PRIMARY KEY, code TEXT, name TEXT, use_yn TEXT, reg_dt DATE",
            "id INT PRIMARY KEY, code TEXT, name_en TEXT, name_ko TEXT, color TEXT, tenant_id INT",
        ] {
            let mut tables = copies(
                &["customer", "product"],
                &[("type", columns), ("status", columns), ("category", columns)],
            );
            tables.push((
                "customer_orders".into(),
                "id INT PRIMARY KEY, customer_type_id INT REFERENCES customer_type(id), product_type_id INT REFERENCES product_type(id), amount INT",
            ));
            assert_eq!(family_warnings(&tables), [""; 0], "{columns}");
        }
    }

    #[test]
    fn copies_are_still_a_family() {
        // Business prefixes whose tables show what they hold.
        let w = family_warnings(&copies(
            &["SEOUL", "BUSAN"],
            &[
                ("ROOMS", "id INT, tenant_id INT, capacity INT, floor INT"),
                ("BOOKINGS", "id INT, tenant_id INT, room_id INT, guest TEXT"),
                ("SITES", "id INT, tenant_id INT, city TEXT, address TEXT"),
            ],
        ));
        assert!(
            w.len() == 1 && w[0].contains("(busan, seoul; 3 shared tables"),
            "{w:?}"
        );
        // Prefixes that say copy need no more than equal columns.
        let lookup = "id INT, code TEXT, name TEXT";
        let w = family_warnings(&copies(
            &["OLD", "NEW"],
            &[("TYPE", lookup), ("STATUS", lookup), ("CATEGORY", lookup)],
        ));
        assert!(
            w.len() == 1 && w[0].contains("(new, old; 3 shared tables"),
            "{w:?}"
        );
    }

    #[test]
    fn a_column_naming_the_other_family_is_no_crossing() {
        let mut tables = copies(
            &["old", "new"],
            &[
                ("rooms", "id INT PRIMARY KEY, capacity INT"),
                ("sites", "id INT PRIMARY KEY, city TEXT"),
            ],
        );
        tables.push((
            "old_bookings".into(),
            "id INT PRIMARY KEY, guest TEXT, nights INT, paid INT, room_id INT REFERENCES new_rooms(id), new_rooms_id INT REFERENCES new_rooms(id)",
        ));
        tables.push((
            "new_bookings".into(),
            "id INT PRIMARY KEY, guest TEXT, nights INT, paid INT, room_id INT REFERENCES new_rooms(id)",
        ));
        let w = family_warnings(&tables);
        assert!(
            w.iter()
                .any(|w| w.contains("old_bookings.room_id -> new_rooms")),
            "{w:?}"
        );
        assert!(!w.iter().any(|w| w.contains("new_rooms_id")), "{w:?}");
    }
}
