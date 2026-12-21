//! Reads an OWL or RDFS ontology written in Turtle into an [`OntologySchema`].
//!
//! Understood: `owl:Class` / `rdfs:Class` (with `rdfs:subClassOf`, `rdfs:label`,
//! `rdfs:comment`), `owl:ObjectProperty` and `owl:DatatypeProperty` (or `rdf:Property`,
//! told apart by an XSD range) with `rdfs:domain` and `rdfs:range`, `owl:FunctionalProperty`
//! (each source has one target) and `rdfs:subPropertyOf`.
//!
//! OBO Foundry ontologies (BFO, RO, CL...) and other numbered vocabularies (NCI
//! `C12401`, MA `MA_0000001`): a class or object property whose IRI is a numbered id
//! ([`is_numbered_iri`]) goes by its `rdfs:label`, else its `skos:prefLabel`, else its
//! first exact synonym (`TCell`, `PART_OF`; a label taken already gets the id after it),
//! with the label text kept in `label`. `IAO:0000115` is the description before
//! `rdfs:comment`, and `oboInOwl:hasExactSynonym` fills `synonyms` (names, like the
//! labels). `oboInOwl:hasRelatedSynonym` and `skos:altLabel` fill `related_synonyms`:
//! never names here, but weaker synonym evidence in Meta Ontology Lean (MOL-99), so a
//! value that repeats a name, label or exact synonym is dropped. `oboInOwl:hasBroadSynonym`
//! and `oboInOwl:hasNarrowSynonym` are not equivalent terms (Meta Ontology Lean does not
//! read them) and stay apart in `broad_synonyms` and `narrow_synonyms`. Any synonym is a
//! literal or a node whose `rdfs:label` is the text. Lookups go through a per-subject
//! [`Index`], so reading grows with the triple count, not its square.
//!
//! Rules kept in the schema: `owl:disjointWith` and `owl:AllDisjointClasses`
//! (`disjoint_with`), `owl:equivalentClass` / `owl:sameAs` / `owl:equivalentProperty` to
//! a named term (`same_as`), `owl:hasKey` (`keys`), `owl:oneOf` on a datatype range
//! (`enum_values`), a QUDT or schema.org unit on a datatype property (`unit`),
//! `owl:InverseFunctionalProperty` (cardinality), `owl:IrreflexiveProperty`,
//! `owl:AsymmetricProperty` (`asymmetric`), `owl:SymmetricProperty` (`symmetric`),
//! `owl:TransitiveProperty` (`transitive`), `owl:inverseOf` between two named object
//! properties (`inverse_of`, once per pair), `owl:propertyDisjointWith` and
//! `owl:AllDisjointProperties` between object properties (relation `disjoint_with`),
//! `owl:propertyChainAxiom` over object properties (`property_chain`),
//! `owl:differentFrom` and `owl:AllDifferent` (`different_from`, when the individuals
//! share one known class), and cardinality / `someValuesFrom` restrictions a class is a
//! subclass of (`constraints`).
//! SHACL shapes (`sh:NodeShape` with `sh:targetClass`, or a class that is its own shape)
//! are read too, by [`super::shacl`]: `sh:property` blocks become typed properties,
//! relations, `required`, `enum_values`, cardinality and `range` / `pattern` /
//! `relation_count` constraints, merged with the OWL definitions of the same file (OWL
//! wins a clash, which is warned).
//! Other OWL rules (`owl:inverseOf` on an anonymous `ObjectInverseOf` or an undeclared
//! property, classes defined by unsupported `owl:Restriction` expressions...) and
//! SHACL rules the schema cannot hold (`sh:or`,
//! `sh:xone`, `sh:and`, `sh:not`, `sh:sparql`, `sh:qualifiedValueShape`, `sh:closed`...)
//! cannot be expressed in the schema: [`schema_from_turtle_with_warnings`] names each
//! kind, its count and its targets, and the CLI puts them in `meta.warnings` and on
//! stderr. Other triples are skipped.
//!
//! The parser covers the Turtle grammar such files use: `@prefix` / `PREFIX`, `@base`,
//! `a`, `;` and `,` lists, `[ ]` blank nodes, `( )` lists, and literals with a language
//! tag or datatype.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use tracing::{debug, info};

use super::{EntityTypeDef, OntologySchema, PropertyDef, RelationTypeDef, SchemaConstraint};

pub(crate) const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
pub(crate) const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
pub(crate) const OWL: &str = "http://www.w3.org/2002/07/owl#";
pub(crate) const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
pub(crate) const SH: &str = "http://www.w3.org/ns/shacl#";

use std::hash::{Hash, Hasher};

#[derive(Debug, Clone)]
pub(crate) enum Term {
    Iri(String),
    Blank(String),
    Literal {
        value: String,
        datatype: Option<String>,
        lang: Option<String>,
    },
}

impl Term {
    pub(crate) fn literal(
        value: impl Into<String>,
        datatype: Option<String>,
        lang: Option<String>,
    ) -> Self {
        let value = value.into();
        let lang = lang
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty());
        let datatype = if lang.is_some() {
            None
        } else {
            datatype.filter(|d| !d.is_empty())
        };
        Term::Literal {
            value,
            datatype,
            lang,
        }
    }

    pub(crate) fn plain_literal(value: impl Into<String>) -> Self {
        Self::literal(value, None, None)
    }

    /// RDF 1.1 canonical key for literal equivalence:
    /// - language tags are compared ASCII-case-insensitively and take precedence over datatype
    /// - plain literals (datatype = None) are equivalent to `xsd:string`
    /// - different datatypes and plain-vs-lang-tagged literals remain distinct
    fn canonical_literal<'a>(
        value: &'a str,
        datatype: &'a Option<String>,
        lang: &'a Option<String>,
    ) -> (&'a str, Option<&'a str>, Option<String>) {
        let norm_lang = lang
            .as_deref()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty());
        if norm_lang.is_some() {
            (value, None, norm_lang)
        } else {
            let norm_dt = datatype
                .as_deref()
                .filter(|d| !d.is_empty() && *d != "http://www.w3.org/2001/XMLSchema#string");
            (value, norm_dt, None)
        }
    }
}

impl PartialEq for Term {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Term::Iri(a), Term::Iri(b)) => a == b,
            (Term::Blank(a), Term::Blank(b)) => a == b,
            (
                Term::Literal {
                    value: av,
                    datatype: ad,
                    lang: al,
                },
                Term::Literal {
                    value: bv,
                    datatype: bd,
                    lang: bl,
                },
            ) => Self::canonical_literal(av, ad, al) == Self::canonical_literal(bv, bd, bl),
            _ => false,
        }
    }
}

impl Eq for Term {}

impl Hash for Term {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Term::Iri(i) => {
                0u8.hash(state);
                i.hash(state);
            }
            Term::Blank(b) => {
                1u8.hash(state);
                b.hash(state);
            }
            Term::Literal {
                value,
                datatype,
                lang,
            } => {
                2u8.hash(state);
                Self::canonical_literal(value, datatype, lang).hash(state);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum LitDatatype {
    Iri(String),
    Pname(String),
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Iri(String),
    Pname(String),
    Blank(String),
    Lit {
        value: String,
        datatype: Option<LitDatatype>,
        lang: Option<String>,
    },
    Word(String),
    Punct(char),
    /// Text the tokenizer could not read (an unclosed string or IRI), kept only when
    /// reading data with recovery: the statement holding it fails, the rest is read.
    Bad(String),
}

/// The tokens of `src` and the 1-based line each starts on. With `recover`, an unclosed
/// string or IRI becomes a [`Tok::Bad`] that ends at its line, instead of failing the file.
fn tokenize(src: &str, recover: bool) -> Result<(Vec<Tok>, Vec<u32>), String> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let mut lines: Vec<u32> = Vec::new();
    let mut line: u32 = 1;
    // Index of the next newline at or after `from` (or the end).
    let eol = |from: usize| (from..c.len()).find(|&k| c[k] == '\n').unwrap_or(c.len());
    while i < c.len() {
        let ch = c[i];
        if ch == '\n' {
            line += 1;
        }
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '#' {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let tok_line = line;
        match ch {
            '<' => {
                let s = i + 1;
                while i < c.len() && c[i] != '>' && !(recover && c[i] == '\n') {
                    i += 1;
                }
                if i >= c.len() || c[i] != '>' {
                    if !recover {
                        return Err(format!("line {line}: unclosed IRI"));
                    }
                    out.push(Tok::Bad(format!("line {tok_line}: unclosed IRI")));
                    lines.push(tok_line);
                    continue;
                }
                out.push(Tok::Iri(c[s..i].iter().collect()));
                i += 1;
            }
            '"' | '\'' => {
                let q = ch;
                let start = i;
                let long = i + 2 < c.len() && c[i + 1] == q && c[i + 2] == q;
                i += if long { 3 } else { 1 };
                let mut v = String::new();
                let mut closed = false;
                loop {
                    if i >= c.len() || (recover && !long && c[i] == '\n') {
                        break;
                    }
                    if c[i] == '\\' && i + 1 < c.len() {
                        v.push(match c[i + 1] {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            o => o,
                        });
                        i += 2;
                        continue;
                    }
                    if long {
                        if c[i] == q && i + 2 < c.len() && c[i + 1] == q && c[i + 2] == q {
                            i += 3;
                            closed = true;
                            break;
                        }
                    } else if c[i] == q {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if c[i] == '\n' {
                        line += 1;
                    }
                    v.push(c[i]);
                    i += 1;
                }
                if !closed {
                    if !recover {
                        return Err(format!("line {line}: unclosed string"));
                    }
                    out.push(Tok::Bad(format!("line {tok_line}: unclosed string")));
                    lines.push(tok_line);
                    i = eol(start);
                    line = tok_line;
                    continue;
                }
                // Language tag or datatype: preserve for RDF 1.1 literal semantics.
                let mut lang = None;
                let mut datatype = None;
                if i < c.len() && c[i] == '@' {
                    i += 1;
                    let s = i;
                    while i < c.len() && (c[i].is_alphanumeric() || c[i] == '-') {
                        i += 1;
                    }
                    let tag: String = c[s..i].iter().collect();
                    if !tag.is_empty() {
                        lang = Some(tag.to_ascii_lowercase());
                    }
                } else if i + 1 < c.len() && c[i] == '^' && c[i + 1] == '^' {
                    i += 2;
                    if i < c.len() && c[i] == '<' {
                        let s = i + 1;
                        while i < c.len() && c[i] != '>' && !(recover && c[i] == '\n') {
                            i += 1;
                        }
                        if i >= c.len() || c[i] != '>' {
                            if !recover {
                                return Err(format!("line {line}: unclosed datatype IRI"));
                            }
                            out.push(Tok::Bad(format!("line {tok_line}: unclosed datatype IRI")));
                            lines.push(tok_line);
                            continue;
                        }
                        datatype = Some(LitDatatype::Iri(c[s..i].iter().collect()));
                        i += 1;
                    } else {
                        let s = i;
                        while i < c.len()
                            && !c[i].is_whitespace()
                            && !matches!(c[i], ';' | ',' | ']' | ')' | '}')
                        {
                            if c[i] == '.' && c.get(i + 1).is_none_or(|n| n.is_whitespace()) {
                                break;
                            }
                            i += 1;
                        }
                        let pn: String = c[s..i].iter().collect();
                        if !pn.is_empty() {
                            datatype = Some(LitDatatype::Pname(pn));
                        }
                    }
                }
                out.push(Tok::Lit {
                    value: v,
                    datatype,
                    lang,
                });
            }
            '.' | ';' | ',' | '[' | ']' | '(' | ')' | '{' | '}' => {
                out.push(Tok::Punct(ch));
                i += 1;
            }
            _ => {
                let s = i;
                while i < c.len()
                    && !c[i].is_whitespace()
                    && !matches!(
                        c[i],
                        ';' | ',' | '[' | ']' | '(' | ')' | '{' | '}' | '<' | '"'
                    )
                {
                    // A final `.` ends the statement, not the name.
                    if c[i] == '.' && c.get(i + 1).is_none_or(|n| n.is_whitespace() || *n == '#') {
                        break;
                    }
                    i += 1;
                }
                let w: String = c[s..i].iter().collect();
                if w.is_empty() {
                    if !recover {
                        return Err(format!("line {line}: unexpected '{ch}'"));
                    }
                    out.push(Tok::Bad(format!("line {tok_line}: unexpected '{ch}'")));
                    lines.push(tok_line);
                    i += 1;
                    continue;
                }
                if let Some(b) = w.strip_prefix("_:") {
                    out.push(Tok::Blank(b.to_string()));
                } else if w.contains(':') && !w.starts_with('@') {
                    out.push(Tok::Pname(w));
                } else {
                    out.push(Tok::Word(w));
                }
            }
        }
        lines.push(tok_line);
    }
    Ok((out, lines))
}

struct Parser {
    toks: Vec<Tok>,
    /// The 1-based line each token starts on.
    lines: Vec<u32>,
    at: usize,
    prefixes: HashMap<String, String>,
    base: String,
    triples: Vec<(Term, String, Term)>,
    /// Per triple: the line its predicate starts on, and its graph (0 = default graph,
    /// else 1 + an index into `graphs`).
    triple_lines: Vec<u32>,
    triple_graphs: Vec<u32>,
    graphs: Vec<String>,
    graph: u32,
    blanks: usize,
    /// Skip a broken statement (noted in `errors`) instead of failing the file.
    recover: bool,
    errors: Vec<(u32, String)>,
    /// The last [`Tok::Bad`] a statement ran into.
    bad_at: Option<usize>,
}

impl Parser {
    fn new(text: &str, recover: bool) -> Result<Self, String> {
        let (toks, lines) = tokenize(text, recover)?;
        Ok(Parser {
            toks,
            lines,
            at: 0,
            prefixes: HashMap::new(),
            base: String::new(),
            triples: Vec::new(),
            triple_lines: Vec::new(),
            triple_graphs: Vec::new(),
            graphs: Vec::new(),
            graph: 0,
            blanks: 0,
            recover,
            errors: Vec::new(),
            bad_at: None,
        })
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.at).cloned();
        self.at += 1;
        t
    }

    /// The line of the next token (the last line once the tokens run out).
    fn line(&self) -> u32 {
        self.lines
            .get(self.at)
            .or(self.lines.last())
            .copied()
            .unwrap_or(1)
    }

    fn push(&mut self, t: Triple, line: u32) {
        self.triples.push(t);
        self.triple_lines.push(line);
        self.triple_graphs.push(self.graph);
    }

    fn iri(&self, raw: &str) -> String {
        if raw.contains("://") || raw.starts_with("urn:") || self.base.is_empty() {
            raw.to_string()
        } else {
            format!("{}{raw}", self.base)
        }
    }

    fn expand(&self, pname: &str) -> Result<String, String> {
        let (p, local) = pname.split_once(':').unwrap_or(("", pname));
        self.prefixes
            .get(p)
            .map(|ns| format!("{ns}{local}"))
            .ok_or_else(|| format!("unknown prefix '{p}:' in '{pname}'"))
    }

    fn term(&mut self) -> Result<Term, String> {
        let line = self.line();
        match self.next() {
            Some(Tok::Iri(s)) => Ok(Term::Iri(self.iri(&s))),
            Some(Tok::Pname(p)) => Ok(Term::Iri(self.expand(&p)?)),
            Some(Tok::Blank(b)) => Ok(Term::Blank(b)),
            Some(Tok::Lit {
                value,
                datatype,
                lang,
            }) => {
                let dt = match datatype {
                    Some(LitDatatype::Iri(i)) => Some(self.iri(&i)),
                    Some(LitDatatype::Pname(p)) => Some(self.expand(&p)?),
                    None => None,
                };
                Ok(Term::literal(value, dt, lang))
            }
            Some(Tok::Word(w)) if w == "a" => Ok(Term::Iri(format!("{RDF}type"))),
            Some(Tok::Word(w)) => {
                let dt = if w == "true" || w == "false" {
                    Some(format!("{XSD}boolean"))
                } else if w.parse::<i64>().is_ok() {
                    Some(format!("{XSD}integer"))
                } else if w.contains(['e', 'E']) && w.parse::<f64>().is_ok() {
                    Some(format!("{XSD}double"))
                } else if w.contains('.') && w.parse::<f64>().is_ok() {
                    Some(format!("{XSD}decimal"))
                } else {
                    None
                };
                Ok(Term::literal(w, dt, None))
            }
            Some(Tok::Punct('[')) => {
                self.blanks += 1;
                let b = Term::Blank(format!("b{}", self.blanks));
                if self.peek() != Some(&Tok::Punct(']')) {
                    self.predicate_objects(&b)?;
                }
                match self.next() {
                    Some(Tok::Punct(']')) => Ok(b),
                    other => Err(format!("expected ']' but found {other:?}")),
                }
            }
            Some(Tok::Punct('(')) => {
                // An RDF collection: `rdf:first` / `rdf:rest` cells ending in `rdf:nil`.
                let mut items = Vec::new();
                while self.peek().is_some_and(|t| *t != Tok::Punct(')')) {
                    items.push(self.term()?);
                }
                self.next();
                let mut rest = Term::Iri(format!("{RDF}nil"));
                for item in items.into_iter().rev() {
                    self.blanks += 1;
                    let cell = Term::Blank(format!("list{}", self.blanks));
                    self.push((cell.clone(), format!("{RDF}first"), item), line);
                    self.push((cell.clone(), format!("{RDF}rest"), rest), line);
                    rest = cell;
                }
                Ok(rest)
            }
            Some(Tok::Bad(msg)) => {
                self.bad_at = Some(self.at - 1);
                Err(msg)
            }
            other => Err(format!("expected a term but found {other:?}")),
        }
    }

    fn predicate_objects(&mut self, subject: &Term) -> Result<(), String> {
        loop {
            let line = self.line();
            let pred = match self.term()? {
                Term::Iri(p) => p,
                other => return Err(format!("a predicate must be an IRI, not {other:?}")),
            };
            loop {
                let obj = self.term()?;
                self.push((subject.clone(), pred.clone(), obj), line);
                if self.peek() == Some(&Tok::Punct(',')) {
                    self.next();
                    continue;
                }
                break;
            }
            if self.peek() == Some(&Tok::Punct(';')) {
                while self.peek() == Some(&Tok::Punct(';')) {
                    self.next();
                }
                if matches!(
                    self.peek(),
                    Some(Tok::Punct('.')) | Some(Tok::Punct(']')) | Some(Tok::Punct('}')) | None
                ) {
                    return Ok(());
                }
                continue;
            }
            return Ok(());
        }
    }

    fn run(&mut self) -> Result<(), String> {
        self.statements(false)
    }

    /// Statements up to the end (or, inside a TriG graph block, up to its `}`). With
    /// `recover`, a statement that fails is noted with its first line, its triples are
    /// dropped and reading goes on after its `.`.
    fn statements(&mut self, in_graph: bool) -> Result<(), String> {
        while let Some(t) = self.peek() {
            if in_graph && *t == Tok::Punct('}') {
                return Ok(());
            }
            let (start_line, start_tok, start_triples) = (self.line(), self.at, self.triples.len());
            if let Err(e) = self.statement(in_graph) {
                if !self.recover {
                    return Err(e);
                }
                let e = match e.strip_prefix("line ") {
                    Some(_) => e,
                    None => format!("line {start_line}: {e}"),
                };
                self.errors.push((start_line, e));
                self.triples.truncate(start_triples);
                self.triple_lines.truncate(start_triples);
                self.triple_graphs.truncate(start_triples);
                // An unclosed string or IRI ends its line: the statement is cut there and
                // the next line starts the next one.
                if let Some(k) = self.bad_at.take().filter(|&k| k >= start_tok) {
                    let next_line = self.lines.get(k + 1).copied().unwrap_or(u32::MAX);
                    if next_line > self.lines[k] {
                        self.at = k + 1;
                        continue;
                    }
                }
                // Else go on after the next `.` (or before a graph's closing `}`).
                if self.at <= start_tok {
                    self.at = start_tok + 1;
                }
                while let Some(t) = self.peek() {
                    if in_graph && *t == Tok::Punct('}') {
                        break;
                    }
                    let dot = *t == Tok::Punct('.');
                    self.at += 1;
                    if dot {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn statement(&mut self, in_graph: bool) -> Result<(), String> {
        let Some(t) = self.peek().cloned() else {
            return Ok(());
        };
        match t {
            Tok::Word(w)
                if w.eq_ignore_ascii_case("@prefix") || w.eq_ignore_ascii_case("prefix") =>
            {
                self.next();
                let p = match self.next() {
                    Some(Tok::Pname(p)) => p.trim_end_matches(':').to_string(),
                    other => return Err(format!("expected a prefix name, found {other:?}")),
                };
                let ns = match self.next() {
                    Some(Tok::Iri(i)) => i,
                    other => return Err(format!("expected a namespace IRI, found {other:?}")),
                };
                self.prefixes.insert(p, ns);
                if w.starts_with('@') {
                    self.next();
                }
            }
            Tok::Word(w) if w.eq_ignore_ascii_case("@base") || w.eq_ignore_ascii_case("base") => {
                self.next();
                if let Some(Tok::Iri(i)) = self.next() {
                    self.base = i;
                }
                if w.starts_with('@') {
                    self.next();
                }
            }
            // TriG: `GRAPH <g> { ... }`, `<g> { ... }` or `{ ... }` (the default graph).
            Tok::Word(w) if !in_graph && w.eq_ignore_ascii_case("graph") => {
                self.next();
                let g = self.term()?;
                self.graph_block(Some(g))?;
            }
            Tok::Punct('{') if !in_graph => self.graph_block(None)?,
            _ => {
                let s = self.term()?;
                if !in_graph && self.peek() == Some(&Tok::Punct('{')) {
                    return self.graph_block(Some(s));
                }
                if self.peek() != Some(&Tok::Punct('.')) {
                    self.predicate_objects(&s)?;
                }
                match self.peek() {
                    Some(Tok::Punct('.')) => {
                        self.next();
                    }
                    // The last statement of a TriG graph may leave out its `.`.
                    Some(Tok::Punct('}')) if in_graph => {}
                    other => {
                        return Err(format!(
                            "expected '.' at the end of a statement, found {other:?}"
                        ))
                    }
                }
            }
        }
        Ok(())
    }

    /// A TriG graph block: its statements carry the graph's name.
    fn graph_block(&mut self, name: Option<Term>) -> Result<(), String> {
        match self.next() {
            Some(Tok::Punct('{')) => {}
            other => return Err(format!("expected '{{' to open a graph, found {other:?}")),
        }
        let outer = self.graph;
        self.graph = match name {
            Some(Term::Iri(i)) | Some(Term::Blank(i)) => {
                match self.graphs.iter().position(|g| *g == i) {
                    Some(k) => k as u32 + 1,
                    None => {
                        self.graphs.push(i);
                        self.graphs.len() as u32
                    }
                }
            }
            _ => 0,
        };
        let res = self.statements(true);
        self.graph = outer;
        res?;
        match self.next() {
            Some(Tok::Punct('}')) => {}
            other => return Err(format!("expected '}}' to close a graph, found {other:?}")),
        }
        if self.peek() == Some(&Tok::Punct('.')) {
            self.next();
        }
        Ok(())
    }
}

/// Triples read from an RDF data file, each with where it is written.
#[derive(Default)]
pub(crate) struct LocatedTriples {
    pub triples: Vec<Triple>,
    /// Per triple: its 1-based line (0 when unknown), its locator (0 = none, else 1 + an
    /// index into `names`: a JSON Pointer or an XML element path) and its named graph
    /// (the same way).
    pub lines: Vec<u32>,
    pub pointers: Vec<u32>,
    pub graphs: Vec<u32>,
    pub names: Vec<String>,
    /// Statements skipped as unreadable: their first line and what was wrong.
    pub errors: Vec<(u32, String)>,
    /// What the reader left unread on purpose (an external XML entity), one line each.
    pub notes: Vec<String>,
}

/// Every triple of a Turtle or TriG document with the line its predicate starts on and
/// its graph; a broken statement is skipped and noted, the rest is read.
pub(crate) fn parse_located(text: &str) -> Result<LocatedTriples, String> {
    let mut p = Parser::new(text, true)?;
    p.run()?;
    let n = p.triples.len();
    Ok(LocatedTriples {
        triples: p.triples,
        lines: p.triple_lines,
        pointers: vec![0; n],
        graphs: p.triple_graphs,
        names: p.graphs,
        errors: p.errors,
        notes: Vec::new(),
    })
}

/// True when `text` looks like Turtle rather than JSON or YAML.
pub fn looks_like_turtle(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .is_some_and(|l| {
            let low = l.to_ascii_lowercase();
            low.starts_with("@prefix")
                || low.starts_with("prefix ")
                || low.starts_with("@base")
                || low.starts_with("base <")
        })
}

pub(crate) fn local_name(iri: &str) -> String {
    iri.rsplit(['#', '/', ':'])
        .next()
        .unwrap_or(iri)
        .to_string()
}

pub(crate) fn upper_snake(s: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if c.is_uppercase() && prev_lower {
                out.push('_');
            }
            out.extend(c.to_uppercase());
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
            prev_lower = false;
        }
    }
    out.trim_end_matches('_').to_string()
}

pub(crate) fn xsd_type(iri: &str) -> Option<&'static str> {
    let l = iri.strip_prefix(XSD)?;
    Some(match l {
        "integer" | "int" | "long" | "short" | "nonNegativeInteger" | "positiveInteger" => {
            "integer"
        }
        "decimal" | "double" | "float" => "number",
        "boolean" => "boolean",
        "date" | "gYear" | "gYearMonth" => "date",
        "dateTime" => "datetime",
        _ => "string",
    })
}

/// Parses an OWL / RDFS ontology in Turtle into a schema.
/// Every triple of a Turtle document as `(subject, predicate, object)`: IRIs expanded,
/// blank nodes as `_:<label>`, literals as their text (language tag and datatype
/// dropped). Fails on what this reader cannot parse (unknown prefix, missing `.`).
pub fn parse_triples(text: &str) -> Result<Vec<(String, String, String)>, String> {
    let mut p = Parser::new(text, false)?;
    p.run()?;
    let show = |t: Term| match t {
        Term::Iri(i) => i,
        Term::Blank(b) => format!("_:{b}"),
        Term::Literal { value, .. } => value,
    };
    Ok(p.triples
        .into_iter()
        .map(|(s, pr, o)| (show(s), pr, show(o)))
        .collect())
}

/// Every triple of a Turtle (or N-Triples) document as reader terms.
pub(crate) fn parse_terms(text: &str) -> Result<Vec<Triple>, String> {
    let mut p = Parser::new(text, false)?;
    p.run()?;
    Ok(p.triples)
}

pub fn schema_from_turtle(text: &str) -> Result<OntologySchema, String> {
    schema_from_turtle_with_warnings(text).map(|(s, _)| s)
}

/// OWL terms the reader turns into schema, or that say nothing about the data.
const OWL_READ: &[&str] = &[
    "Class",
    "ObjectProperty",
    "DatatypeProperty",
    "FunctionalProperty",
    "AnnotationProperty",
    "Ontology",
    "Thing",
    "NamedIndividual",
    "versionInfo",
    "versionIRI",
    "priorVersion",
    "backwardCompatibleWith",
    "incompatibleWith",
    "deprecated",
];

/// Parts of an `owl:Restriction`; reported with the restriction, not on their own.
const OWL_RESTRICTION_PARTS: &[&str] = &[
    "onProperty",
    "someValuesFrom",
    "allValuesFrom",
    "hasValue",
    "hasSelf",
    "cardinality",
    "minCardinality",
    "maxCardinality",
    "qualifiedCardinality",
    "minQualifiedCardinality",
    "maxQualifiedCardinality",
    "onClass",
    "onDataRange",
];

pub(crate) const AUX_INVERSE_PREFIX: &str = "_aux:inv:";

pub(crate) type Triple = (Term, String, Term);

/// The triples about each subject, in file order: what a subject says is one lookup
/// instead of a pass over every triple, so a schema of 300,000 triples (an OBO ontology
/// such as CL) reads in about the time it takes to parse.
pub(crate) struct Index<'a> {
    by_subject: HashMap<&'a Term, Vec<u32>>,
    triples: &'a [Triple],
}

impl<'a> Index<'a> {
    pub(crate) fn new(triples: &'a [Triple]) -> Self {
        let mut by_subject: HashMap<&'a Term, Vec<u32>> = HashMap::with_capacity(triples.len() / 3);
        for (i, t) in triples.iter().enumerate() {
            by_subject.entry(&t.0).or_default().push(i as u32);
        }
        Self {
            by_subject,
            triples,
        }
    }

    /// Every triple whose subject is `s`, in file order.
    pub(crate) fn about<'s>(&'s self, s: &Term) -> impl Iterator<Item = &'a Triple> + 's {
        let triples = self.triples;
        self.by_subject
            .get(s)
            .into_iter()
            .flatten()
            .map(move |&i| &triples[i as usize])
    }

    fn about_iri<'s>(&'s self, s: &str) -> impl Iterator<Item = &'a Triple> + 's {
        self.about(&Term::Iri(s.to_string()))
    }

    /// The objects of `s pred ?o`, in file order.
    fn objects(&self, s: &str, pred: &str) -> Vec<Term> {
        self.about_iri(s)
            .filter(|(_, p, _)| p == pred)
            .map(|(.., o)| o.clone())
            .collect()
    }

    /// The first triple `s pred ?o`.
    fn first(&self, s: &Term, pred: &str) -> Option<&'a Triple> {
        self.about(s).find(|(_, p, _)| p == pred)
    }
}

/// One warning per kind of OWL rule the schema cannot hold: its kind, how many and on
/// what, such as `owl:disjointWith not read (2): Employee disjointWith Team; ...`.
fn unread_owl_rules(
    all: &[(Term, String, Term)],
    idx: &Index,
    read: &HashSet<Triple>,
) -> Vec<String> {
    let triples: Vec<&Triple> = all.iter().filter(|t| !read.contains(*t)).collect();
    let triples = &triples[..];
    let rdf_type = format!("{RDF}type");
    let owl_local = |iri: &str| iri.strip_prefix(OWL).map(str::to_string);
    // Terms the file describes go by their local name, others by their full IRI.
    let described: std::collections::HashSet<&str> = triples
        .iter()
        .filter_map(|(s, ..)| match s {
            Term::Iri(i) => Some(i.as_str()),
            _ => None,
        })
        .collect();
    // An anonymous class goes by the named term and predicate that point at it
    // (`atLocation domain` for the union `rdfs:domain` names), so a reader can tell
    // which rule it was part of.
    let mut blank_owner: HashMap<&Term, (&str, String)> = HashMap::new();
    for (s, p, o) in all {
        if let (Term::Iri(s), Term::Blank(_)) = (s, o) {
            blank_owner
                .entry(o)
                .or_insert_with(|| (s.as_str(), local_name(p)));
        }
    }
    let simple = |t: &Term| match t {
        Term::Iri(i) if described.contains(i.as_str()) || i.starts_with(OWL) => local_name(i),
        Term::Iri(i) => i.clone(),
        Term::Blank(_) => match blank_owner.get(t) {
            Some((s, p)) => format!("{} {p}", local_name(s)),
            None => "an anonymous class".into(),
        },
        Term::Literal { value, .. } => format!("\"{value}\""),
    };
    // An RDF list (`owl:propertyChainAxiom`, `owl:members`) shows its items.
    let rdf_first = format!("{RDF}first");
    let name = |t: &Term| match t {
        Term::Blank(_) if idx.first(t, &rdf_first).is_some() => format!(
            "( {} )",
            list_items_in(idx, t)
                .iter()
                .map(&simple)
                .collect::<Vec<_>>()
                .join(" ")
        ),
        other => simple(other),
    };
    let restriction_iri = Term::Iri(format!("{OWL}Restriction"));
    let restrictions: Vec<&Term> = triples
        .iter()
        .filter(|(_, p, o)| *p == rdf_type && *o == restriction_iri)
        .map(|(s, ..)| s)
        .collect();
    let restriction_set: HashSet<&Term> = restrictions.iter().copied().collect();
    // The first named subject that points at each restriction.
    let mut owners: HashMap<&Term, &Term> = HashMap::new();
    for (s, _, o) in triples.iter() {
        if matches!(s, Term::Iri(_)) && restriction_set.contains(o) {
            owners.entry(o).or_insert(s);
        }
    }
    let owner = |b: &Term| -> String {
        owners
            .get(b)
            .map(|s| name(s))
            .unwrap_or_else(|| "an anonymous class".into())
    };
    let unread_about = |r: &Term| idx.about(r).filter(|t| !read.contains(*t));
    // kind -> targets, in file order.
    let mut kinds: Vec<(String, Vec<String>)> = Vec::new();
    let mut add = |kind: String, target: String| match kinds.iter_mut().find(|(k, _)| *k == kind) {
        Some((_, t)) => t.push(target),
        None => kinds.push((kind, vec![target])),
    };
    let on_property = format!("{OWL}onProperty");
    for r in &restrictions {
        let parts: Vec<String> = unread_about(r)
            .filter(|(_, p, _)| *p != rdf_type)
            .filter_map(|(_, p, o)| owl_local(p).map(|l| (l, o)))
            .filter(|(l, _)| l != "onProperty")
            .map(|(l, o)| format!("{l} {}", name(o)))
            .collect();
        let on = unread_about(r)
            .find(|(_, p, _)| *p == on_property)
            .map(|(.., o)| name(o))
            .unwrap_or_default();
        add(
            "owl:Restriction (class defined by a condition)".into(),
            format!("{} ({on} {})", owner(r), parts.join(", ")).replace(" )", ")"),
        );
    }
    for (s, p, o) in triples.iter().copied() {
        if restriction_set.contains(s) || restriction_set.contains(o) {
            continue;
        }
        if *p == rdf_type {
            if let Some(l) = match o {
                Term::Iri(i) => owl_local(i),
                _ => None,
            } {
                if !OWL_READ.contains(&l.as_str()) && l != "Restriction" {
                    add(format!("owl:{l}"), name(s));
                }
            }
        } else if let Some(l) = owl_local(p) {
            if !OWL_READ.contains(&l.as_str()) && !OWL_RESTRICTION_PARTS.contains(&l.as_str()) {
                add(format!("owl:{l}"), format!("{} {l} {}", name(s), name(o)));
            }
        }
        // SHACL rules are reported by `shacl::read_shapes`.
    }
    kinds
        .into_iter()
        .map(|(kind, targets)| {
            format!(
                "OWL schema: {kind} not read ({}): {}",
                targets.len(),
                targets.join("; ")
            )
        })
        .collect()
}

/// `rdfs:subClassOf` and `rdfs:subPropertyOf` links between named terms the schema does
/// not hold: a class or relation keeps one parent, so a second one (`End subClassOf
/// EntityInfluence, InstantaneousEvent`) is named here, as is a link between properties
/// that are no relation (annotation and datatype properties). Every link is listed.
fn unkept_hierarchy(
    triples: &[Triple],
    entity_types: &[EntityTypeDef],
    relation_types: &[RelationTypeDef],
    read: &HashSet<Triple>,
) -> Vec<String> {
    let sub_class = format!("{RDFS}subClassOf");
    let sub_prop = format!("{RDFS}subPropertyOf");
    let class_by: HashMap<&str, &EntityTypeDef> = entity_types
        .iter()
        .filter_map(|e| Some((e.iri.as_deref()?, e)))
        .collect();
    let rel_by: HashMap<&str, &RelationTypeDef> = relation_types
        .iter()
        .filter_map(|r| Some((r.iri.as_deref()?, r)))
        .collect();
    let builtin = |i: &str| i.starts_with(OWL) || i.starts_with(RDFS) || i.starts_with(RDF);
    let mut classes: Vec<String> = Vec::new();
    let mut props: Vec<String> = Vec::new();
    for t @ (s, p, o) in triples {
        if *p == sub_prop
            && (!matches!(s, Term::Iri(_)) || !matches!(o, Term::Iri(_)))
            && !read.contains(t)
        {
            let name = |term: &Term| match term {
                Term::Iri(iri) => local_name(iri),
                _ => "an anonymous expression".into(),
            };
            props.push(format!("{} subPropertyOf {}", name(s), name(o)));
            continue;
        }
        let (Term::Iri(s), Term::Iri(o)) = (s, o) else {
            continue;
        };
        if builtin(o) {
            continue;
        }
        if *p == sub_class {
            let Some(child) = class_by.get(s.as_str()) else {
                continue;
            };
            let parent = class_by
                .get(o.as_str())
                .map(|e| e.name.clone())
                .unwrap_or_else(|| local_name(o));
            if child.subclass_of.as_deref() != Some(parent.as_str()) && child.name != parent {
                classes.push(format!("{} subClassOf {parent}", child.name));
            }
        } else if *p == sub_prop {
            let parent = rel_by
                .get(o.as_str())
                .map(|r| r.name.clone())
                .unwrap_or_else(|| local_name(o));
            match rel_by.get(s.as_str()) {
                Some(r) if r.subclass_of.as_deref() == Some(parent.as_str()) => {}
                Some(r) => props.push(format!("{} subPropertyOf {parent}", r.name)),
                None => props.push(format!("{} subPropertyOf {parent}", local_name(s))),
            }
        }
    }
    let mut out = Vec::new();
    for (kind, items) in [
        ("rdfs:subClassOf superclass beyond the first", classes),
        (
            "rdfs:subPropertyOf of a property that is no relation, or a second parent",
            props,
        ),
    ] {
        if !items.is_empty() {
            info!(
                kind,
                links = items.len(),
                "rdf schema: hierarchy links not kept"
            );
            out.push(format!(
                "OWL schema: {kind} not read ({}): {}",
                items.len(),
                items.join("; ")
            ));
        }
    }
    out
}

/// Deterministically chooses the best human-readable text among literals:
/// prefers untagged or `@en` literals, then `@en-*`, then the first literal.
fn pick_preferred_literal(terms: &[Term]) -> Option<String> {
    let lits: Vec<(&str, Option<&str>)> = terms
        .iter()
        .filter_map(|t| match t {
            Term::Literal { value, lang, .. } => Some((value.as_str(), lang.as_deref())),
            _ => None,
        })
        .collect();
    lits.iter()
        .find(|(_, lang)| lang.is_none() || *lang == Some("en"))
        .or_else(|| {
            lits.iter()
                .find(|(_, lang)| lang.is_some_and(|l| l.starts_with("en-")))
        })
        .or_else(|| lits.first())
        .map(|(v, _)| (*v).to_string())
}

/// [`schema_from_turtle`] plus one warning per kind of OWL rule it could not read.
pub fn schema_from_turtle_with_warnings(
    text: &str,
) -> Result<(OntologySchema, Vec<String>), String> {
    let mut p = Parser::new(text, false)?;
    p.run()?;
    schema_from_triples(p.triples, "Turtle")
}

/// Turns RDF triples (from Turtle, N-Triples, RDF/XML, JSON-LD or an OWL syntax) into a
/// schema plus one warning per kind of OWL rule it could not read. `format` names the
/// source in errors and logs.
pub(crate) fn schema_from_triples(
    triples: Vec<Triple>,
    format: &str,
) -> Result<(OntologySchema, Vec<String>), String> {
    let started = std::time::Instant::now();
    let idx = Index::new(&triples);
    // Triples turned into schema; whatever OWL / SHACL is left is reported as not read.
    let mut read: HashSet<Triple> = HashSet::new();
    let mut warnings = Vec::new();
    let mut data_properties = HashSet::new();
    let rdf_type = format!("{RDF}type");
    let iri_of = |t: &Term| match t {
        Term::Iri(i) => Some(i.clone()),
        _ => None,
    };
    let types_of = |s: &str| -> Vec<String> {
        idx.about_iri(s)
            .filter(|(_, pr, _)| *pr == rdf_type)
            .filter_map(|(_, _, o)| iri_of(o))
            .collect()
    };
    let objects = |s: &str, pred: &str| -> Vec<Term> { idx.objects(s, pred) };
    // An OBO definition (`IAO:0000115`) first, then a comment, then the label or the
    // preferred label, unless that only repeats the term's IRI name (`Person`,
    // `PART_OF` for `part_of`).
    let text_of = |s: &str| -> Option<String> {
        let fold = |t: &str| -> String {
            t.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        };
        [OBO_DEFINITION.to_string(), format!("{RDFS}comment")]
            .iter()
            .find_map(|pred| pick_preferred_literal(&objects(s, pred)))
            .or_else(|| {
                [format!("{RDFS}label"), format!("{SKOS}prefLabel")]
                    .iter()
                    .find_map(|pred| pick_preferred_literal(&objects(s, pred)))
                    .filter(|l| fold(l) != fold(&local_name(s)))
            })
    };
    let label_of = |s: &str| pick_preferred_literal(&objects(s, &format!("{RDFS}label")));
    let pref_label_of = |s: &str| pick_preferred_literal(&objects(s, &format!("{SKOS}prefLabel")));
    // A synonym is a literal, or a node (`[ a oio:Synonym ; rdfs:label "spleen" ]`) whose
    // label is the text.
    let synonym_texts = |s: &str, preds: &[String], out: &mut Vec<String>| {
        for pred in preds {
            for o in objects(s, pred) {
                let text = match o {
                    Term::Literal { value, .. } => Some(value),
                    node => pick_preferred_literal(
                        &idx.about(&node)
                            .filter(|(_, p, _)| *p == format!("{RDFS}label"))
                            .map(|(.., o)| o.clone())
                            .collect::<Vec<_>>(),
                    ),
                };
                if let Some(t) = text {
                    let t = t.trim();
                    if !t.is_empty() && !out.iter().any(|x| x == t) {
                        out.push(t.to_string());
                    }
                }
            }
        }
    };
    let exact_preds = [format!("{OBO_IN_OWL}hasExactSynonym")];
    let related_preds = [
        format!("{OBO_IN_OWL}hasRelatedSynonym"),
        format!("{SKOS}altLabel"),
    ];
    let broad_preds = [format!("{OBO_IN_OWL}hasBroadSynonym")];
    let narrow_preds = [format!("{OBO_IN_OWL}hasNarrowSynonym")];
    // Exact synonyms are names of the term; related, broad and narrow ones are not.
    let synonyms_of = |s: &str| -> Vec<String> {
        let mut out = Vec::new();
        synonym_texts(s, &exact_preds, &mut out);
        out
    };
    // The non-name synonyms of `s` read from `preds`, less any that repeats one of its
    // names (`name`, its label, preferred label or an exact synonym).
    let other_synonyms_of = |s: &str, name: &str, preds: &[String]| -> Vec<String> {
        let mut names = synonyms_of(s);
        names.extend(label_of(s));
        names.extend(pref_label_of(s));
        names.push(name.to_string());
        let mut out = Vec::new();
        synonym_texts(s, preds, &mut out);
        out.retain(|r| !names.contains(r));
        out
    };
    // What names a term with a numbered IRI: its label, else its preferred label, else its
    // first exact synonym.
    let name_label_of = |s: &str| {
        label_of(s)
            .or_else(|| pref_label_of(s))
            .or_else(|| synonyms_of(s).into_iter().next())
    };
    // The label text kept beside a name made from it: a numbered term's label or preferred
    // label, any term's preferred label (how this engine writes it back), when it is not
    // the name itself.
    let label_text = |s: &str, name: &str| -> Option<String> {
        let l = if is_numbered_iri(s) {
            label_of(s).or_else(|| pref_label_of(s))
        } else {
            pref_label_of(s)
        };
        l.filter(|l| l != name && !l.trim().is_empty())
    };

    let mut subjects: Vec<String> = Vec::new();
    let mut seen_subjects: HashSet<&str> = HashSet::new();
    for (s, _, _) in &triples {
        if let Term::Iri(i) = s {
            if seen_subjects.insert(i.as_str()) {
                subjects.push(i.clone());
            }
        }
    }
    let sub_class = format!("{RDFS}subClassOf");
    let equivalent_class = format!("{OWL}equivalentClass");
    let sub_property = format!("{RDFS}subPropertyOf");
    // Declarations are optional in OWL. These axiom positions identify object
    // properties and classes even when they have no explicit rdf:type triple.
    let datatype_property = format!("{OWL}DatatypeProperty");
    let annotation_property = format!("{OWL}AnnotationProperty");
    let range = format!("{RDFS}range");
    let literal = format!("{RDFS}Literal");
    let is_data_or_annotation = |property| {
        types_of(property)
            .iter()
            .any(|k| k == &datatype_property || k == &annotation_property)
            || objects(property, &range)
                .iter()
                .any(|o| iri_of(o).is_some_and(|r| xsd_type(&r).is_some() || r == literal))
    };
    let mut self_classes = Vec::new();
    let mut expression_properties = HashSet::new();
    let mut remember_property = |iri: &str| {
        if expression_properties.insert(iri.to_string()) && !seen_subjects.contains(iri) {
            subjects.push(iri.to_string());
        }
    };
    for (s, p, o) in &triples {
        if let Some((class, restriction, _)) = self_axiom(s, p, o, &sub_class, &equivalent_class) {
            if let Some((property, _)) = self_restriction(&idx, restriction) {
                if !is_data_or_annotation(property) {
                    self_classes.push(class);
                    remember_property(property);
                }
            }
        } else if *p == sub_property {
            if let (Term::Iri(child), Term::Blank(_)) = (s, o) {
                if let Some((property, _)) = inverse_expression(&idx, o) {
                    if !is_data_or_annotation(child) && !is_data_or_annotation(property) {
                        remember_property(child);
                        remember_property(property);
                    }
                }
            }
        }
    }
    let class_kinds = [format!("{OWL}Class"), format!("{RDFS}Class")];
    let mut classes: Vec<String> = subjects
        .iter()
        .filter(|s| types_of(s).iter().any(|t| class_kinds.contains(t)))
        .cloned()
        .collect();
    let mut class_set: HashSet<String> = classes.iter().cloned().collect();
    // Classes SHACL shapes target or point to, for a file that has shapes only.
    for c in super::shacl::shape_classes(&triples) {
        if class_set.insert(c.clone()) {
            classes.push(c);
        }
    }
    // Classes only named as a parent, domain or range still count.
    let named_by = [
        format!("{RDFS}subClassOf"),
        format!("{RDFS}domain"),
        format!("{RDFS}range"),
    ];
    for (_, pr, o) in &triples {
        if named_by.contains(pr) {
            if let Some(i) = iri_of(o) {
                if xsd_type(&i).is_none()
                    && !i.starts_with(RDFS)
                    && !i.starts_with(OWL)
                    && class_set.insert(i.clone())
                {
                    classes.push(i);
                }
            }
        }
    }
    for c in self_classes {
        if !c.starts_with(OWL) && !c.starts_with(RDFS) && class_set.insert(c.clone()) {
            classes.push(c.clone());
        }
    }
    // A class with a numbered IRI (`.../obo/CL_0000000`, `nci#NCI_C12727`) goes by its
    // label (`T cell` -> `TCell`); a label another class already goes by takes the id
    // after it (`Cell_GO_0005623`).
    let class_names = obo_names(&classes, &name_label_of, label_type_name, local_name);
    let class_name = |iri: &str| {
        class_names
            .get(iri)
            .cloned()
            .unwrap_or_else(|| local_name(iri))
    };

    let mut entity_types: Vec<EntityTypeDef> = classes
        .iter()
        .map(|c| {
            let parent = objects(c, &format!("{RDFS}subClassOf"))
                .into_iter()
                .filter_map(|o| iri_of(&o))
                .find(|o| class_set.contains(o));
            let mut properties = BTreeMap::new();
            properties.insert(
                "name".to_string(),
                PropertyDef {
                    prop_type: "string".into(),
                    required: false,
                    description: None,
                    enum_values: None,
                    unit: None,
                    aliases: Vec::new(),
                },
            );
            let name = class_name(c);
            let related_synonyms = other_synonyms_of(c, &name, &related_preds);
            let broad_synonyms = other_synonyms_of(c, &name, &broad_preds);
            let narrow_synonyms = other_synonyms_of(c, &name, &narrow_preds);
            EntityTypeDef {
                label: label_text(c, &name),
                name,
                description: text_of(c),
                properties,
                keys: vec!["name".into()],
                synonyms: synonyms_of(c),
                related_synonyms,
                broad_synonyms,
                narrow_synonyms,
                iri: Some(c.clone()),
                iri_source: None,
                same_as: Vec::new(),
                subclass_of: parent.map(|p| class_name(&p)),
                disjoint_with: Vec::new(),
                partition_key: Vec::new(),
                implied_name: true,
            }
        })
        .collect();

    let mut relation_types: Vec<RelationTypeDef> = Vec::new();
    let prop_kinds = [
        format!("{OWL}ObjectProperty"),
        format!("{OWL}DatatypeProperty"),
        format!("{RDF}Property"),
        format!("{OWL}FunctionalProperty"),
        // These OWL characteristics also identify object properties.
        format!("{OWL}ReflexiveProperty"),
        format!("{OWL}SymmetricProperty"),
        format!("{OWL}TransitiveProperty"),
    ];
    let mut skipped = 0usize;
    let class_at: HashMap<String, usize> = {
        let mut m = HashMap::new();
        for (i, e) in entity_types.iter().enumerate() {
            if let Some(iri) = &e.iri {
                m.entry(iri.clone()).or_insert(i);
            }
        }
        m
    };
    let object_props: Vec<String> = subjects
        .iter()
        .filter(|s| {
            let kinds = types_of(s);
            let literal_range = objects(s, &format!("{RDFS}range"))
                .into_iter()
                .find_map(|o| iri_of(&o))
                .is_some_and(|r| xsd_type(&r).is_some() || r == format!("{RDFS}Literal"));
            (kinds.iter().any(|t| prop_kinds.contains(t)) || expression_properties.contains(*s))
                && !kinds.contains(&format!("{OWL}DatatypeProperty"))
                && !literal_range
        })
        .cloned()
        .collect();
    let rel_names = obo_names(&object_props, &name_label_of, upper_snake, |iri| {
        upper_snake(&local_name(iri))
    });
    let rel_name = |iri: &str| {
        if let Some((_, suffix)) = iri.rsplit_once(AUX_INVERSE_PREFIX) {
            if suffix == local_name(iri) && !suffix.is_empty() {
                return format!("{AUX_INVERSE_PREFIX}{suffix}");
            }
        }
        rel_names
            .get(iri)
            .cloned()
            .unwrap_or_else(|| upper_snake(&local_name(iri)))
    };
    let obo_labeled = class_names.len() + rel_names.len();
    for s in &subjects {
        let kinds = types_of(s);
        if !kinds.iter().any(|t| prop_kinds.contains(t)) && !expression_properties.contains(s) {
            continue;
        }
        let domain = objects(s, &format!("{RDFS}domain"))
            .into_iter()
            .find_map(|o| iri_of(&o));
        let range = objects(s, &format!("{RDFS}range"))
            .into_iter()
            .find_map(|o| iri_of(&o));
        let datatype = kinds.contains(&format!("{OWL}DatatypeProperty"))
            || range
                .as_deref()
                .is_some_and(|r| xsd_type(r).is_some() || r == format!("{RDFS}Literal"));
        let local = local_name(s);
        if datatype {
            data_properties.insert(s.as_str());
            let mut ty = range.as_deref().and_then(xsd_type);
            // `rdfs:domain [ a owl:Class ; owl:unionOf ( :A :B ) ]`: each member class.
            let mut domains: Vec<String> = domain.into_iter().collect();
            if domains.is_empty() {
                let union_of = format!("{OWL}unionOf");
                for b in objects(s, &format!("{RDFS}domain")) {
                    if !matches!(b, Term::Blank(_)) {
                        continue;
                    }
                    if let Some(t) = idx.first(&b, &union_of) {
                        read.insert(t.clone());
                        domains.extend(list_items_in(&idx, &t.2).iter().filter_map(iri_of));
                    }
                }
            }
            if domains.is_empty() {
                debug!(property = %s, "datatype property without rdfs:domain skipped");
                skipped += 1;
                continue;
            }
            // Read each range once, even if the property belongs to several classes.
            let one_of = format!("{OWL}oneOf");
            let mut enum_values = None;
            for range in objects(s, &format!("{RDFS}range")) {
                for t in idx.about(&range).filter(|(_, p, _)| *p == one_of) {
                    read.insert(t.clone());
                    let (items, complete) = walk_list(&idx, &t.2);
                    if !complete
                        || items.is_empty()
                        || items
                            .iter()
                            .any(|item| !matches!(item, Term::Literal { .. }))
                    {
                        warnings.push(format!(
                            "OWL schema: owl:oneOf not read for data property {local} (expected a nonempty list of literals)"
                        ));
                        continue;
                    }
                    if enum_values.is_none() {
                        ty = ty.or_else(|| infer_one_of_xsd_type(&items));
                        enum_values = Some(
                            items
                                .into_iter()
                                .filter_map(|item| match item {
                                    Term::Literal { value, .. } => Some(value),
                                    _ => None,
                                })
                                .collect(),
                        );
                    } else {
                        warnings.push(format!(
                            "OWL schema: owl:oneOf not read for data property {local} (another enumeration was kept)"
                        ));
                    }
                }
            }
            for d in domains {
                let Some(et) = class_at.get(&d).map(|&i| &mut entity_types[i]) else {
                    continue;
                };
                {
                    let property = to_snake(&local);
                    et.implied_name &= property != "name";
                    // Every `rdfs:label` and `skos:altLabel` text other than the property's own
                    // name is a name a table header may use for it (`Full Name`, `氏名`).
                    let mut aliases: Vec<String> = Vec::new();
                    for pred in [format!("{RDFS}label"), format!("{SKOS}altLabel")] {
                        for o in objects(s, &pred) {
                            if let Term::Literal { value, .. } = o {
                                let v = value.trim();
                                let own = |n: &str| {
                                    n.chars()
                                        .filter(|c| c.is_alphanumeric())
                                        .flat_map(char::to_lowercase)
                                        .collect::<String>()
                                };
                                if !v.is_empty()
                                    && own(v) != own(&property)
                                    && !aliases.iter().any(|a| a == v)
                                {
                                    aliases.push(v.to_string());
                                }
                            }
                        }
                    }
                    et.properties.insert(
                        property,
                        PropertyDef {
                            prop_type: ty.unwrap_or("string").to_string(),
                            required: false,
                            description: text_of(s),
                            enum_values: enum_values.clone(),
                            unit: unit_of(&idx, s),
                            aliases,
                        },
                    );
                }
            }
            continue;
        }
        let parent = objects(s, &format!("{RDFS}subPropertyOf"))
            .into_iter()
            .filter_map(|o| iri_of(&o))
            .next();
        let name = rel_name(s);
        // `skos:altLabel` texts are the names a table column may give the relation's
        // other end (`manager` for `reportsTo`).
        let mut aliases: Vec<String> = Vec::new();
        for o in objects(s, &format!("{SKOS}altLabel")) {
            if let Term::Literal { value, .. } = o {
                let v = value.trim();
                if !v.is_empty() && !aliases.iter().any(|a| a == v) {
                    aliases.push(v.to_string());
                }
            }
        }
        relation_types.push(RelationTypeDef {
            aliases,
            roles: Default::default(),
            label: label_text(s, &name),
            name,
            description: text_of(s),
            // `owl:Thing`, `rdfs:Resource` or a class outside the file: any type.
            source: domain
                .filter(|d| classes.contains(d))
                .map(|d| class_name(&d))
                .unwrap_or_else(|| "*".into()),
            target: range
                .filter(|r| classes.contains(r))
                .map(|r| class_name(&r))
                .unwrap_or_else(|| "*".into()),
            properties: BTreeMap::new(),
            cardinality: kinds
                .contains(&format!("{OWL}FunctionalProperty"))
                .then(|| "many_to_one".to_string()),
            iri: Some(s.clone()),
            iri_source: None,
            same_as: Vec::new(),
            subclass_of: parent.map(|p| rel_name(&p)),
            disjoint_with: Vec::new(),
            key_columns: Vec::new(),
            key_name: None,
            separator: None,
        });
    }
    // Two vocabularies can name a class or property alike (`org:Organization` and
    // `foaf:Organization`): the first keeps the name, the others become its `same_as`.
    let mut seen: HashSet<String> = HashSet::new();
    let mut merged: Vec<(String, String)> = Vec::new();
    entity_types.retain(|e| {
        if seen.insert(e.name.clone()) {
            true
        } else {
            merged.push((e.name.clone(), e.iri.clone().unwrap_or_default()));
            false
        }
    });
    for (name, iri) in merged {
        debug!(class = %name, iri = %iri, "class name taken by another vocabulary; kept as same_as");
        if let Some(e) = entity_types.iter_mut().find(|e| e.name == name) {
            if !iri.is_empty() && !e.same_as.contains(&iri) {
                e.same_as.push(iri);
            }
        }
    }
    for e in &mut entity_types {
        if e.subclass_of.as_deref() == Some(e.name.as_str()) {
            e.subclass_of = None;
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    relation_types.retain(|r| {
        let fresh = seen.insert(r.name.clone());
        if !fresh {
            debug!(relation = %r.name, iri = ?r.iri, "property name taken by another vocabulary; skipped");
        }
        fresh
    });
    // A sub-property whose parent is not in the file keeps no parent.
    let names: HashSet<String> = relation_types.iter().map(|r| r.name.clone()).collect();
    for r in &mut relation_types {
        if r.subclass_of.as_ref().is_some_and(|p| !names.contains(p)) {
            r.subclass_of = None;
        }
    }
    if entity_types.is_empty() {
        return Err(format!(
            "the {format} file declares no owl:Class, rdfs:Class or sh:NodeShape target"
        ));
    }
    read_owl_keys(
        &idx,
        &mut entity_types,
        &data_properties,
        &mut read,
        &mut warnings,
    );
    let mut constraints = Vec::new();
    read_owl_rules(
        &idx,
        &mut entity_types,
        &mut relation_types,
        &mut constraints,
        &mut read,
    );
    read_inverse_superproperties(&idx, &mut relation_types, &mut constraints, &mut read);
    warnings.sort_unstable();
    warnings.extend(unread_owl_rules(&triples, &idx, &read));
    let owl_not_read = warnings.len();
    let shacl = super::shacl::read_shapes(
        &triples,
        &mut entity_types,
        &mut relation_types,
        &mut constraints,
    );
    if shacl.shapes > 0 {
        info!(
            shapes = shacl.shapes,
            constraints_mapped = shacl.mapped,
            rules_not_read = shacl.not_read,
            format,
            "SHACL shapes read"
        );
    }
    warnings.extend(shacl.warnings);
    warnings.extend(unkept_hierarchy(
        &triples,
        &entity_types,
        &relation_types,
        &read,
    ));
    info!(
        elapsed_ms = started.elapsed().as_millis() as u64,
        obo_labeled,
        classes = entity_types.len(),
        relations = relation_types.len(),
        datatype_properties_skipped = skipped,
        owl_rules_read = read.len(),
        constraints = constraints.len(),
        relation_characteristics = constraints
            .iter()
            .filter(|c| matches!(c.kind.as_str(), "symmetric" | "transitive" | "inverse_of"))
            .count(),
        owl_rules_not_read = owl_not_read,
        triples = triples.len(),
        format,
        "schema read from RDF triples"
    );
    // The CLI prints these on stderr and the run keeps them in `meta.warnings`.
    for w in &warnings {
        debug!("{w}");
    }
    let class_order: HashMap<&str, usize> = classes
        .iter()
        .enumerate()
        .rev()
        .map(|(i, c)| (c.as_str(), i))
        .collect();
    entity_types.sort_by_key(|e| e.iri.as_deref().and_then(|i| class_order.get(i).copied()));
    Ok((
        OntologySchema {
            entity_types,
            relation_types,
            constraints,
            saved_queries: Vec::new(),
        },
        warnings,
    ))
}

/// OBO's definition annotation (`IAO:0000115`), read before `rdfs:comment`.
const OBO_DEFINITION: &str = "http://purl.obolibrary.org/obo/IAO_0000115";
pub(crate) const OBO_IN_OWL: &str = "http://www.geneontology.org/formats/oboInOwl#";
pub(crate) const SKOS: &str = "http://www.w3.org/2004/02/skos/core#";

/// An IRI whose local name is an opaque numbered id rather than a word: OBO
/// (`.../obo/CL_0000000`, `MA_0000001`), `PREFIX_` ids such as `NCI_C12727`, and bare ids
/// such as `C12727` (one to three letters, at least four digits) or `12727`.
pub(crate) fn is_numbered_iri(iri: &str) -> bool {
    if is_obo_iri(iri) {
        return true;
    }
    let local = iri.rsplit(['#', '/']).next().unwrap_or("");
    let id = match local.split_once('_') {
        Some((prefix, rest))
            if prefix.starts_with(|c: char| c.is_ascii_alphabetic())
                && prefix.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            rest
        }
        _ => local,
    };
    let letters = id.chars().take_while(|c| c.is_ascii_alphabetic()).count();
    let digits = &id[letters..];
    let numbered = !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit());
    let prefixed = id.len() < local.len();
    numbered && letters <= 3 && (prefixed || letters == 0 || digits.len() >= 4)
}

/// An OBO Foundry term IRI: `.../obo/PREFIX_digits` (`http://purl.obolibrary.org/obo/CL_0000000`).
fn is_obo_iri(iri: &str) -> bool {
    let Some((base, local)) = iri.rsplit_once('/') else {
        return false;
    };
    let Some((prefix, digits)) = local.split_once('_') else {
        return false;
    };
    base.ends_with("/obo")
        && prefix.starts_with(|c: char| c.is_ascii_alphabetic())
        && prefix.chars().all(|c| c.is_ascii_alphanumeric())
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
}

/// A label as a type name: each word capitalized and joined (`T cell` -> `TCell`,
/// `native cell` -> `NativeCell`); a leading digit gets `T` before it.
fn label_type_name(label: &str) -> String {
    let mut out = String::new();
    for word in label
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let mut cs = word.chars();
        if let Some(f) = cs.next() {
            out.extend(f.to_uppercase());
            out.push_str(cs.as_str());
        }
    }
    if out.starts_with(|c: char| c.is_numeric()) {
        format!("T{out}")
    } else {
        out
    }
}

/// Names for the numbered terms among `iris` ([`is_numbered_iri`]) that have a label:
/// `from_label(label)`, or that name with the term's id after it when another term already
/// goes by it (a term without a label keeps `plain(iri)` and is not in the map).
fn obo_names(
    iris: &[String],
    label_of: &dyn Fn(&str) -> Option<String>,
    from_label: fn(&str) -> String,
    plain: impl Fn(&str) -> String,
) -> HashMap<String, String> {
    let labeled: Vec<(&String, String)> = iris
        .iter()
        .filter(|i| is_numbered_iri(i))
        .filter_map(|i| {
            let label = label_of(i)?;
            // A term labelled with its own name (`CL_0000001` written back by this
            // engine) keeps that name.
            if label == plain(i) {
                return None;
            }
            let name = from_label(&label);
            (!name.is_empty()).then_some((i, name))
        })
        .collect();
    let mut out = HashMap::with_capacity(labeled.len());
    if labeled.is_empty() {
        return out;
    }
    let named: HashSet<&str> = labeled.iter().map(|(i, _)| i.as_str()).collect();
    let mut taken: HashSet<String> = iris
        .iter()
        .filter(|i| !named.contains(i.as_str()))
        .map(|i| plain(i))
        .collect();
    let mut clashes = 0usize;
    for (iri, base) in labeled {
        let mut name = base.clone();
        if taken.contains(&name) {
            clashes += 1;
            let with_id = format!("{base}_{}", local_name(iri));
            name = with_id.clone();
            let mut n = 2usize;
            while taken.contains(&name) {
                name = format!("{with_id}_{n}");
                n += 1;
            }
        }
        taken.insert(name.clone());
        out.insert(iri.clone(), name);
    }
    debug!(
        labeled = out.len(),
        clashes, "numbered terms named by their label"
    );
    out
}

/// Members of the RDF list that starts at `head`, in order.
pub(crate) fn list_items(triples: &[Triple], head: &Term) -> Vec<Term> {
    list_items_in(&Index::new(triples), head)
}

/// [`list_items`] over an index built once for many lists.
fn list_items_in(idx: &Index, head: &Term) -> Vec<Term> {
    walk_list(idx, head).0
}

/// Also reports whether traversal reached rdf:nil, so callers can reject a partial list.
fn walk_list(idx: &Index, head: &Term) -> (Vec<Term>, bool) {
    let (first, rest, nil) = (
        format!("{RDF}first"),
        format!("{RDF}rest"),
        Term::Iri(format!("{RDF}nil")),
    );
    let mut out = Vec::new();
    let mut cur = head.clone();
    // Bounded by the triple count, so a cyclic list cannot loop forever.
    for _ in 0..idx.triples.len() {
        if cur == nil {
            break;
        }
        let Some(item) = idx.first(&cur, &first) else {
            break;
        };
        out.push(item.2.clone());
        match idx.first(&cur, &rest) {
            Some(next) => cur = next.2.clone(),
            None => break,
        }
    }
    (out, cur == nil)
}

/// Predicates (by local name) that give a datatype property's unit of measure:
/// QUDT `qudt:unit` / `qudt:hasUnit`, schema.org `unitCode` / `unitText`, or a plain `unit`.
const UNIT_PREDICATES: &[&str] = &["unit", "hasUnit", "unitOfMeasure", "unitCode", "unitText"];

/// The unit a property declares, as written: a literal's text or the unit's full IRI.
fn unit_of(idx: &Index, property: &str) -> Option<String> {
    idx.about_iri(property)
        .filter(|(_, p, _)| UNIT_PREDICATES.contains(&local_name(p).as_str()))
        .find_map(|(.., o)| match o {
            Term::Literal { value, .. } | Term::Iri(value) => Some(value.clone()),
            Term::Blank(_) => None,
        })
}

fn self_axiom<'a>(
    subject: &'a Term,
    predicate: &str,
    object: &'a Term,
    sub_class: &str,
    equivalent: &str,
) -> Option<(&'a String, &'a Term, &'static [&'static str])> {
    match (subject, object) {
        (Term::Iri(c), Term::Blank(_)) if predicate == sub_class => Some((c, object, &["self"])),
        (Term::Blank(_), Term::Iri(c)) if predicate == sub_class => {
            Some((c, subject, &["self_rev"]))
        }
        (Term::Iri(c), Term::Blank(_)) if predicate == equivalent => {
            Some((c, object, &["self", "self_rev"]))
        }
        (Term::Blank(_), Term::Iri(c)) if predicate == equivalent => {
            Some((c, subject, &["self", "self_rev"]))
        }
        _ => None,
    }
}

fn inverse_expression<'a>(
    idx: &Index<'a>,
    expression: &Term,
) -> Option<(&'a String, Vec<&'a Triple>)> {
    let inverse = format!("{OWL}inverseOf");
    let rdf_type = format!("{RDF}type");
    let property = Term::Iri(format!("{OWL}ObjectProperty"));
    let mut original = None;
    let mut parts = Vec::new();
    for t @ (_, p, o) in idx.about(expression) {
        if *p == inverse {
            let Term::Iri(iri) = o else { return None };
            if original.is_some_and(|other| other != iri) {
                return None;
            }
            original = Some(iri);
        } else if *p != rdf_type || *o != property {
            return None;
        }
        parts.push(t);
    }
    Some((original?, parts))
}

/// The schema only holds a simple self restriction on one named object property.
fn self_restriction<'a>(idx: &Index<'a>, node: &Term) -> Option<(&'a str, Vec<&'a Triple>)> {
    let rdf_type = format!("{RDF}type");
    let restriction = Term::Iri(format!("{OWL}Restriction"));
    let class = Term::Iri(format!("{OWL}Class"));
    let mut parts = Vec::new();
    let (mut typed, mut on, mut has_self) = (false, None, false);
    for triple @ (_, pred, object) in idx.about(node) {
        if *pred == rdf_type && *object == restriction {
            typed = true;
        } else if *pred == rdf_type && *object == class {
            // An optional declaration of the anonymous class.
        } else {
            match (pred.strip_prefix(OWL), object) {
                (Some("onProperty"), Term::Iri(iri))
                    if on.is_none() || on == Some(iri.as_str()) =>
                {
                    on = Some(iri.as_str());
                }
                (
                    Some("hasSelf"),
                    Term::Literal {
                        value,
                        datatype,
                        lang: None,
                    },
                ) if matches!(value.trim(), "true" | "1")
                    && datatype.as_deref().and_then(|dt| dt.strip_prefix(XSD))
                        == Some("boolean") =>
                {
                    has_self = true;
                }
                (Some("equivalentClass") | None, _) => continue,
                _ => return None,
            }
        }
        parts.push(triple);
    }
    Some((on.filter(|_| typed && has_self)?, parts))
}

/// A named sub-property of an anonymous inverse gets a named inverse as its parent.
fn read_inverse_superproperties(
    idx: &Index,
    relations: &mut Vec<RelationTypeDef>,
    constraints: &mut Vec<SchemaConstraint>,
    read: &mut HashSet<Triple>,
) {
    let sub_property = format!("{RDFS}subPropertyOf");
    let by_iri: HashMap<_, _> = relations
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((r.iri.clone()?, i)))
        .collect();
    let mut names: HashSet<_> = relations.iter().map(|r| r.name.clone()).collect();
    let mut inverses = HashMap::new();
    for link @ (child, predicate, expression) in idx.triples {
        let (Term::Iri(child), Term::Blank(_)) = (child, expression) else {
            continue;
        };
        if *predicate != sub_property {
            continue;
        }
        let Some(&child) = by_iri.get(child) else {
            continue;
        };
        let Some((original, parts)) = inverse_expression(idx, expression) else {
            continue;
        };
        let Some(&original) = by_iri.get(original) else {
            continue;
        };
        if let Some(parent) = &relations[child].subclass_of {
            if inverses.get(&original) == Some(parent) {
                read.insert(link.clone());
                read.extend(parts.into_iter().cloned());
            }
            continue;
        }
        let name = inverses.entry(original).or_insert_with(|| {
            let original = &relations[original];
            let original_name = original.name.clone();
            let stem = format!("{AUX_INVERSE_PREFIX}{}", original.name);
            let mut name = stem.clone();
            for suffix in 2.. {
                if names.insert(name.clone()) {
                    break;
                }
                name = format!("{stem}_{suffix}");
            }
            relations.push(RelationTypeDef {
                name: name.clone(),
                source: original.target.clone(),
                target: original.source.clone(),
                description: None,
                properties: BTreeMap::new(),
                cardinality: None,
                aliases: Vec::new(),
                roles: Default::default(),
                label: None,
                iri: None,
                iri_source: None,
                same_as: Vec::new(),
                subclass_of: None,
                disjoint_with: Vec::new(),
                key_columns: Vec::new(),
                key_name: None,
                separator: None,
            });
            constraints.push(SchemaConstraint {
                kind: "inverse_of".into(),
                target: name.clone(),
                params: json!({"relation": original_name}),
            });
            name
        });
        relations[child].subclass_of = Some(name.clone());
        read.insert(link.clone());
        read.extend(parts.into_iter().cloned());
    }
}

/// An entity type can hold one key tuple. Choose the lexicographically first
/// tuple by sorted property name, while preserving the chosen axiom's member order.
fn read_owl_keys(
    idx: &Index,
    entity_types: &mut [EntityTypeDef],
    data_properties: &HashSet<&str>,
    read: &mut HashSet<Triple>,
    warnings: &mut Vec<String>,
) {
    let predicate = format!("{OWL}hasKey");
    for entity in entity_types {
        let Some(iri) = &entity.iri else { continue };
        let mut candidates = Vec::new();
        for triple in idx.about_iri(iri).filter(|(_, p, _)| *p == predicate) {
            read.insert(triple.clone());
            let (items, complete) = walk_list(idx, &triple.2);
            let keys: Vec<_> = items
                .iter()
                .filter_map(|item| match item {
                    Term::Iri(iri) if data_properties.contains(iri.as_str()) => {
                        Some(to_snake(&local_name(iri)))
                    }
                    _ => None,
                })
                .collect();
            if !complete || keys.is_empty() || keys.len() != items.len() {
                let names: Vec<_> = items
                    .iter()
                    .map(|item| match item {
                        Term::Iri(iri) => local_name(iri),
                        Term::Blank(_) => "anonymous property expression".into(),
                        Term::Literal { value, .. } => format!("{value:?}"),
                    })
                    .collect();
                warnings.push(format!(
                    "OWL schema: owl:hasKey not read for {} ({}): expected a nonempty list of data properties",
                    entity.name, names.join(", ")
                ));
                continue;
            }
            let mut sorted = keys.clone();
            sorted.sort_unstable();
            candidates.push((sorted, keys));
        }
        candidates.sort_unstable();
        let mut candidates = candidates.into_iter();
        if let Some((_, keys)) = candidates.next() {
            entity.keys = keys;
        }
        for (_, keys) in candidates {
            warnings.push(format!(
                "OWL schema: owl:hasKey not read for {} ({}): kept ({})",
                entity.name,
                keys.join(", "),
                entity.keys.join(", ")
            ));
        }
    }
}

/// Reads the OWL rules the schema can hold and marks their triples in `read`:
/// `owl:disjointWith` and `owl:AllDisjointClasses` -> `disjoint_with`;
/// `owl:equivalentClass` / `owl:sameAs` / `owl:equivalentProperty` to a named term ->
/// `same_as`; `owl:hasKey` -> `keys`; `owl:InverseFunctionalProperty` -> cardinality;
/// `owl:IrreflexiveProperty` -> an `irreflexive` constraint; `owl:AsymmetricProperty` ->
/// an `asymmetric` constraint; `owl:SymmetricProperty` / `owl:TransitiveProperty` ->
/// `symmetric` / `transitive`; `owl:ReflexiveProperty` -> `reflexive`; simple
/// `owl:hasSelf` restrictions -> `self` and/or `self_rev`; named `owl:inverseOf` -> one
/// `inverse_of` constraint per pair (`q owl:inverseOf p` after `p owl:inverseOf q` is the
/// same rule); `owl:propertyDisjointWith` and `owl:AllDisjointProperties`
/// between object properties -> relation `disjoint_with`; `owl:propertyChainAxiom` over
/// object properties -> a `property_chain` constraint; `owl:differentFrom` and
/// `owl:AllDifferent` (`owl:distinctMembers` or `owl:members`) -> a `different_from`
/// constraint when the individuals share one known class; and a class's
/// `rdfs:subClassOf [ a owl:Restriction ]` with a cardinality or `someValuesFrom` on an
/// object property -> a `relation_count` constraint, or with a minimum of one on a
/// datatype property -> `required`.
fn read_owl_rules(
    idx: &Index,
    entity_types: &mut [EntityTypeDef],
    relation_types: &mut [RelationTypeDef],
    constraints: &mut Vec<SchemaConstraint>,
    read: &mut HashSet<Triple>,
) {
    let triples = idx.triples;
    let owl = |l: &str| format!("{OWL}{l}");
    let rdf_type = format!("{RDF}type");
    // Types by IRI, first one first; the lists keep their length and order below.
    let by_iri = |iris: Vec<Option<&String>>| {
        let mut m: HashMap<String, usize> = HashMap::with_capacity(iris.len());
        for (i, iri) in iris.into_iter().enumerate() {
            if let Some(iri) = iri {
                m.entry(iri.clone()).or_insert(i);
            }
        }
        m
    };
    let class_ix = by_iri(entity_types.iter().map(|e| e.iri.as_ref()).collect());
    let rel_ix = by_iri(relation_types.iter().map(|r| r.iri.as_ref()).collect());
    let class_at = |iri: &str, _: &[EntityTypeDef]| class_ix.get(iri).copied();
    let rel_at = |iri: &str, _: &[RelationTypeDef]| rel_ix.get(iri).copied();
    let iri = |t: &Term| match t {
        Term::Iri(i) => Some(i.clone()),
        _ => None,
    };
    // A named term: the class's own name when the file defines it, else its full IRI.
    let same_as_name = |t: &str, ets: &[EntityTypeDef]| match class_at(t, ets) {
        Some(i) => ets[i].name.clone(),
        None => t.to_string(),
    };
    let push_unique = |v: &mut Vec<String>, x: String| {
        if !v.contains(&x) {
            v.push(x);
        }
    };

    for t in triples {
        let (s, p, o) = t;
        let (Some(si), oi) = (iri(s), iri(o)) else {
            continue;
        };
        if *p == owl("disjointWith") {
            if let (Some(a), Some(b)) = (
                class_at(&si, entity_types),
                oi.as_deref().and_then(|o| class_at(o, entity_types)),
            ) {
                if a != b {
                    let name = entity_types[b].name.clone();
                    push_unique(&mut entity_types[a].disjoint_with, name);
                    read.insert(t.clone());
                }
            }
        } else if *p == owl("propertyDisjointWith") {
            // Object properties only: a datatype or undeclared property stays unread and
            // is reported in `meta.warnings`.
            if let (Some(a), Some(b)) = (
                rel_at(&si, relation_types),
                oi.as_deref().and_then(|o| rel_at(o, relation_types)),
            ) {
                if a != b {
                    let name = relation_types[b].name.clone();
                    push_unique(&mut relation_types[a].disjoint_with, name);
                    read.insert(t.clone());
                }
            }
        } else if *p == owl("propertyChainAxiom") {
            let Some(a) = rel_at(&si, relation_types) else {
                continue;
            };
            let items = list_items_in(idx, o);
            let chain: Vec<String> = items
                .iter()
                .filter_map(|m| iri(m).and_then(|m| rel_at(&m, relation_types)))
                .map(|i| relation_types[i].name.clone())
                .collect();
            if chain.len() >= 2 && chain.len() == items.len() {
                let c = SchemaConstraint {
                    kind: "property_chain".into(),
                    target: relation_types[a].name.clone(),
                    params: json!({ "chain": chain }),
                };
                if !constraints.contains(&c) {
                    constraints.push(c);
                }
                read.insert(t.clone());
            }
        } else if *p == owl("inverseOf") {
            // Both ends named object properties; `ObjectInverseOf(p)` (a blank subject or
            // object) and an undeclared property stay unread and reach `meta.warnings`.
            if let (Some(a), Some(b)) = (
                rel_at(&si, relation_types),
                oi.as_deref().and_then(|o| rel_at(o, relation_types)),
            ) {
                let (an, bn) = (
                    relation_types[a].name.clone(),
                    relation_types[b].name.clone(),
                );
                let stated = constraints.iter().any(|c| {
                    c.kind == "inverse_of"
                        && c.inverse_relation().is_some_and(|r| {
                            (c.target == an && r == bn) || (c.target == bn && r == an)
                        })
                });
                if !stated {
                    constraints.push(SchemaConstraint {
                        kind: "inverse_of".into(),
                        target: an,
                        params: json!({ "relation": bn }),
                    });
                }
                read.insert(t.clone());
            }
        } else if *p == owl("equivalentClass") || *p == owl("sameAs") {
            if let (Some(a), Some(o)) = (class_at(&si, entity_types), oi) {
                let name = same_as_name(&o, entity_types);
                if name != entity_types[a].name {
                    push_unique(&mut entity_types[a].same_as, name);
                }
                read.insert(t.clone());
            }
        } else if *p == owl("equivalentProperty") {
            if let (Some(a), Some(o)) = (rel_at(&si, relation_types), oi) {
                let name = rel_at(&o, relation_types)
                    .map(|b| relation_types[b].name.clone())
                    .unwrap_or(o);
                if name != relation_types[a].name {
                    push_unique(&mut relation_types[a].same_as, name);
                }
                read.insert(t.clone());
            }
        } else if *p == rdf_type {
            let Some(a) = rel_at(&si, relation_types) else {
                continue;
            };
            if oi.as_deref() == Some(owl("InverseFunctionalProperty").as_str()) {
                let functional = idx.about(s).any(|(_, p2, o2)| {
                    *p2 == rdf_type && iri(o2) == Some(owl("FunctionalProperty"))
                });
                relation_types[a].cardinality = Some(
                    if functional {
                        "one_to_one"
                    } else {
                        "one_to_many"
                    }
                    .to_string(),
                );
                read.insert(t.clone());
            } else if oi.as_deref() == Some(owl("IrreflexiveProperty").as_str()) {
                constraints.push(SchemaConstraint {
                    kind: "irreflexive".into(),
                    target: relation_types[a].name.clone(),
                    params: Value::Null,
                });
                read.insert(t.clone());
            } else if let Some(kind) = match oi.as_deref() {
                Some(o) if o == owl("AsymmetricProperty") => Some("asymmetric"),
                Some(o) if o == owl("ReflexiveProperty") => Some("reflexive"),
                Some(o) if o == owl("SymmetricProperty") => Some("symmetric"),
                Some(o) if o == owl("TransitiveProperty") => Some("transitive"),
                _ => None,
            } {
                let c = SchemaConstraint {
                    kind: kind.into(),
                    target: relation_types[a].name.clone(),
                    params: Value::Null,
                };
                if !constraints.contains(&c) {
                    constraints.push(c);
                }
                read.insert(t.clone());
            }
        }
    }

    let sub_class = format!("{RDFS}subClassOf");
    let equivalent = owl("equivalentClass");
    for link @ (s, p, o) in triples {
        let Some((class, restriction, kinds)) = self_axiom(s, p, o, &sub_class, &equivalent) else {
            continue;
        };
        let Some(class) = class_at(class, entity_types) else {
            continue;
        };
        let Some((on, parts)) = self_restriction(idx, restriction) else {
            continue;
        };
        let Some(rel) = rel_at(on, relation_types) else {
            continue;
        };
        for kind in kinds {
            let constraint = SchemaConstraint {
                kind: (*kind).into(),
                target: entity_types[class].name.clone(),
                params: json!({"relation": relation_types[rel].name}),
            };
            if !constraints.contains(&constraint) {
                constraints.push(constraint);
            }
        }
        read.insert(link.clone());
        read.extend(parts.into_iter().cloned());
    }

    // owl:AllDisjointClasses: every member is disjoint with every other.
    for t in triples
        .iter()
        .filter(|(_, p, o)| *p == rdf_type && *o == Term::Iri(owl("AllDisjointClasses")))
    {
        let Some(members) = idx.first(&t.0, &owl("members")) else {
            continue;
        };
        let idx: Vec<usize> = list_items_in(idx, &members.2)
            .iter()
            .filter_map(|m| iri(m).and_then(|m| class_at(&m, entity_types)))
            .collect();
        for &a in &idx {
            for &b in idx.iter().filter(|&&b| b != a) {
                let name = entity_types[b].name.clone();
                push_unique(&mut entity_types[a].disjoint_with, name);
            }
        }
        read.insert(t.clone());
        read.insert(members.clone());
    }

    // owl:AllDisjointProperties: every member is disjoint with every other. Read only when
    // every member is a known object property, so a datatype or undeclared member keeps
    // the whole axiom in `meta.warnings`.
    for t in triples
        .iter()
        .filter(|(_, p, o)| *p == rdf_type && *o == Term::Iri(owl("AllDisjointProperties")))
    {
        let Some(members) = idx.first(&t.0, &owl("members")) else {
            continue;
        };
        let items = list_items_in(idx, &members.2);
        let mut idx: Vec<usize> = Vec::new();
        for m in &items {
            if let Some(i) = iri(m).and_then(|m| rel_at(&m, relation_types)) {
                if !idx.contains(&i) {
                    idx.push(i);
                }
            }
        }
        if idx.len() < 2 || idx.len() != items.len() {
            continue;
        }
        for &a in &idx {
            for &b in idx.iter().filter(|&&b| b != a) {
                let name = relation_types[b].name.clone();
                push_unique(&mut relation_types[a].disjoint_with, name);
            }
        }
        read.insert(t.clone());
        read.insert(members.clone());
    }

    // Restrictions a named class is a subclass of.
    let sub_class_of = format!("{RDFS}subClassOf");
    for link in triples.iter().filter(|(s, p, o)| {
        *p == sub_class_of && matches!(s, Term::Iri(_)) && matches!(o, Term::Blank(_))
    }) {
        let r = &link.2;
        let parts: Vec<&Triple> = idx.about(r).collect();
        let is_restriction = parts
            .iter()
            .any(|(_, p, o)| *p == rdf_type && *o == Term::Iri(owl("Restriction")));
        let Some(c) = iri(&link.0).and_then(|c| class_at(&c, entity_types)) else {
            continue;
        };
        let Some(on) = parts
            .iter()
            .find(|(_, p, _)| *p == owl("onProperty"))
            .and_then(|t| iri(&t.2))
        else {
            continue;
        };
        if !is_restriction {
            continue;
        }
        let count = |o: &Term| match o {
            Term::Literal { value, .. } => value.trim().parse::<u64>().ok(),
            _ => None,
        };
        let (mut min, mut max, mut class, mut other) = (None, None, None, false);
        for (_, p, o) in &parts {
            let l = p.strip_prefix(OWL).unwrap_or(p);
            match l {
                "onProperty" => {}
                "cardinality" | "qualifiedCardinality" => {
                    min = count(o);
                    max = count(o);
                    other |= min.is_none();
                }
                "minCardinality" | "minQualifiedCardinality" => {
                    min = count(o);
                    other |= min.is_none();
                }
                "maxCardinality" | "maxQualifiedCardinality" => {
                    max = count(o);
                    other |= max.is_none();
                }
                "someValuesFrom" => {
                    min = Some(min.unwrap_or(0).max(1));
                    class = iri(o);
                    other |= class.is_none();
                }
                "onClass" => {
                    class = iri(o);
                    other |= class.is_none();
                }
                _ if *p == rdf_type => {}
                _ => other = true,
            }
        }
        if other || (min.is_none() && max.is_none()) {
            continue;
        }
        if let Some(rel) = rel_at(&on, relation_types) {
            let mut params = json!({ "relation": relation_types[rel].name });
            if let Some(n) = min {
                params["min"] = json!(n);
            }
            if let Some(n) = max {
                params["max"] = json!(n);
            }
            if let Some(cl) = class {
                params["class"] = json!(same_as_name(&cl, entity_types));
            }
            constraints.push(SchemaConstraint {
                kind: "relation_count".into(),
                target: entity_types[c].name.clone(),
                params,
            });
        } else {
            // A datatype property: only "at least one" fits the schema (`required`).
            if max.is_some() || min.unwrap_or(0) == 0 || class.is_some() {
                continue;
            }
            let prop = to_snake(&local_name(&on));
            let mut def = None;
            let mut cur = Some(c);
            for _ in 0..entity_types.len() {
                let Some(i) = cur else { break };
                if let Some(d) = entity_types[i].properties.get(&prop) {
                    def = Some(d.clone());
                    break;
                }
                cur = entity_types[i]
                    .subclass_of
                    .clone()
                    .and_then(|p| entity_types.iter().position(|e| e.name == p));
            }
            let Some(mut def) = def else { continue };
            def.required = true;
            entity_types[c].properties.insert(prop, def);
        }
        read.insert(link.clone());
        for t in parts {
            read.insert(t.clone());
        }
    }

    // Class-level `owl:oneOf` enumerations:
    // - direct: `C owl:oneOf (:Dry :OffDry :Sweet)`
    // - blank class expression: `C owl:equivalentClass [ owl:oneOf (...) ]`
    //   or `C rdfs:subClassOf [ owl:oneOf (...) ]`
    // Empty `owl:oneOf ()` represents an unsatisfiable class and is intentionally
    // left unread so `unread_owl_rules` surfaces a warning.
    let one_of_pred = owl("oneOf");
    let eq_class_pred = owl("equivalentClass");
    let rdfs_label = format!("{RDFS}label");
    let individual_name = |ind_iri: &str| -> String {
        let labels: Vec<Term> = idx
            .about_iri(ind_iri)
            .filter(|(_, p, _)| *p == rdfs_label)
            .map(|(.., o)| o.clone())
            .collect();
        pick_preferred_literal(&labels).unwrap_or_else(|| local_name(ind_iri))
    };
    let extract_individuals = |head: &Term| -> Option<Vec<String>> {
        let items = list_items_in(idx, head);
        if items.is_empty() {
            return None;
        }
        let mut names = Vec::new();
        for item in &items {
            let Term::Iri(ind_iri) = item else {
                return None;
            };
            let n = individual_name(ind_iri);
            if !names.contains(&n) {
                names.push(n);
            }
        }
        (!names.is_empty()).then_some(names)
    };
    let apply_class_enum = |et: &mut EntityTypeDef, names: Vec<String>| {
        let prop = et
            .properties
            .entry("name".to_string())
            .or_insert_with(|| PropertyDef {
                prop_type: "string".into(),
                required: false,
                description: None,
                enum_values: None,
                unit: None,
                aliases: Vec::new(),
            });
        match prop.enum_values.as_mut() {
            Some(existing) => {
                for n in names {
                    if !existing.contains(&n) {
                        existing.push(n);
                    }
                }
            }
            None => prop.enum_values = Some(names),
        }
    };

    for t in triples
        .iter()
        .filter(|(s, p, _)| matches!(s, Term::Iri(_)) && *p == one_of_pred)
    {
        let Some(c) = iri(&t.0).and_then(|c| class_at(&c, entity_types)) else {
            continue;
        };
        if let Some(names) = extract_individuals(&t.2) {
            apply_class_enum(&mut entity_types[c], names);
            read.insert(t.clone());
        }
    }

    for link in triples.iter().filter(|(s, p, o)| {
        matches!(s, Term::Iri(_))
            && (*p == eq_class_pred || *p == sub_class_of)
            && matches!(o, Term::Blank(_))
    }) {
        let Some(c) = iri(&link.0).and_then(|c| class_at(&c, entity_types)) else {
            continue;
        };
        let b = &link.2;
        let parts: Vec<&Triple> = idx.about(b).collect();
        let Some(one_of_triple) = parts.iter().find(|(_, p, _)| *p == one_of_pred) else {
            continue;
        };
        // Only consume pure `owl:oneOf` blank class expressions (no extra OWL combinators).
        let pure = parts.iter().all(|(_, p, o)| {
            *p == one_of_pred
                || (*p == rdf_type
                    && matches!(o, Term::Iri(i) if *i == owl("Class") || *i == format!("{RDFS}Class")))
        });
        if !pure {
            continue;
        }
        if let Some(names) = extract_individuals(&one_of_triple.2) {
            apply_class_enum(&mut entity_types[c], names);
            read.insert(link.clone());
            for t in parts {
                read.insert(t.clone());
            }
        }
    }

    // Individuals a class keeps apart: a pair (`owl:differentFrom`) or a list
    // (`owl:AllDifferent` with `owl:distinctMembers`, else `owl:members`). A member whose
    // class or name is unknown stays unread. Two classes in one list become one
    // constraint each. The same class and the same names are stored once.
    let sub_of = |child: usize, parent: usize| -> bool {
        let parent_name = entity_types[parent].name.as_str();
        let mut cur = entity_types[child].subclass_of.clone();
        for _ in 0..entity_types.len() {
            let Some(n) = cur else { return false };
            if n == parent_name {
                return true;
            }
            cur = entity_types
                .iter()
                .find(|e| e.name == n)
                .and_then(|e| e.subclass_of.clone());
        }
        false
    };
    let class_of = |node: &Term| -> Option<usize> {
        let mut types: Vec<usize> = idx
            .about(node)
            .filter(|(_, p, _)| *p == rdf_type)
            .filter_map(|(_, _, o)| iri(o).as_deref().and_then(|i| class_at(i, entity_types)))
            .collect();
        types.sort();
        types.dedup();
        if types.len() <= 1 {
            return types.pop();
        }
        let specific: Vec<usize> = types
            .iter()
            .copied()
            .filter(|&a| !types.iter().any(|&b| b != a && sub_of(b, a)))
            .collect();
        (specific.len() == 1).then_some(specific[0])
    };
    let ind_name = |node: &Term| -> Option<String> {
        match node {
            Term::Iri(i) => {
                let labels: Vec<Term> = idx
                    .about(node)
                    .filter(|(_, p, _)| *p == rdfs_label)
                    .map(|(.., o)| o.clone())
                    .collect();
                Some(pick_preferred_literal(&labels).unwrap_or_else(|| local_name(i)))
            }
            Term::Blank(id) => Some(format!("_{id}")),
            Term::Literal { .. } => None,
        }
    };
    let same_members = |c: &SchemaConstraint, target: &str, names: &[String]| {
        if c.kind != "different_from" || c.target != target {
            return false;
        }
        let mut got: Vec<&str> = c.members();
        let mut want: Vec<&str> = names.iter().map(String::as_str).collect();
        got.sort();
        want.sort();
        got == want
    };
    let store_diff = |constraints: &mut Vec<SchemaConstraint>, class: usize, names: &[String]| {
        if names.len() < 2 {
            return false;
        }
        let target = entity_types[class].name.clone();
        if constraints.iter().any(|c| same_members(c, &target, names)) {
            return true;
        }
        constraints.push(SchemaConstraint {
            kind: "different_from".into(),
            target,
            params: json!({ "members": names }),
        });
        true
    };

    let different_from = owl("differentFrom");
    for t in triples.iter().filter(|(_, p, _)| *p == different_from) {
        let (Some(a), Some(b)) = (ind_name(&t.0), ind_name(&t.2)) else {
            continue;
        };
        let (Some(ca), Some(cb)) = (class_of(&t.0), class_of(&t.2)) else {
            continue;
        };
        if ca == cb && a != b && store_diff(constraints, ca, &[a, b]) {
            read.insert(t.clone());
        }
    }

    let distinct_members = owl("distinctMembers");
    let members_pred = owl("members");
    for t in triples.iter().filter(|(_, p, o)| {
        *p == rdf_type && matches!(o, Term::Iri(i) if *i == owl("AllDifferent"))
    }) {
        let Some(list) = idx
            .about(&t.0)
            .find(|(_, p, _)| *p == distinct_members || *p == members_pred)
        else {
            continue;
        };
        // `distinctMembers` wins when both are present.
        let list = idx.first(&t.0, &distinct_members).unwrap_or(list);
        let mut unknown = false;
        let mut groups: Vec<(usize, Vec<String>)> = Vec::new();
        for item in list_items_in(idx, &list.2) {
            let (Some(name), Some(cls)) = (ind_name(&item), class_of(&item)) else {
                unknown = true;
                continue;
            };
            match groups.iter_mut().find(|(c, _)| *c == cls) {
                Some((_, names)) => {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                None => groups.push((cls, vec![name])),
            }
        }
        let mut stored = false;
        for (cls, names) in &groups {
            if store_diff(constraints, *cls, names) {
                stored = true;
            }
        }
        if !unknown && stored {
            read.insert(t.clone());
            read.insert(list.clone());
        }
    }
}

/// Infers an XSD-mapped property type when every literal in an `owl:oneOf` datatype
/// enumeration carries a datatype IRI mapping to the same XSD type.
fn infer_one_of_xsd_type(items: &[Term]) -> Option<&'static str> {
    if items.is_empty() {
        return None;
    }
    let mut inferred: Option<&'static str> = None;
    for item in items {
        let Term::Literal {
            datatype: Some(dt), ..
        } = item
        else {
            return None;
        };
        let ty = xsd_type(dt)?;
        match inferred {
            None => inferred = Some(ty),
            Some(prev) if prev == ty => {}
            Some(_) => return None,
        }
    }
    inferred
}

pub(crate) fn to_snake(s: &str) -> String {
    upper_snake(s).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_classes_properties_and_subclasses() {
        let ttl = r#"@prefix : <http://example.org/biz#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
:Person a owl:Class ; rdfs:comment "A human being"@en .
:Company a owl:Class .
:Manager a owl:Class ; rdfs:subClassOf :Person .
:worksFor a owl:ObjectProperty , owl:FunctionalProperty ; rdfs:domain :Person ; rdfs:range :Company .
:founded a owl:DatatypeProperty ; rdfs:domain :Company ; rdfs:range xsd:date .
"#;
        let s = schema_from_turtle(ttl).unwrap();
        let names: Vec<&str> = s.entity_types.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Person", "Company", "Manager"]);
        assert_eq!(s.entity_types[2].subclass_of.as_deref(), Some("Person"));
        assert_eq!(
            s.entity_types[0].description.as_deref(),
            Some("A human being")
        );
        let r = &s.relation_types[0];
        assert_eq!(
            (r.name.as_str(), r.source.as_str(), r.target.as_str()),
            ("WORKS_FOR", "Person", "Company")
        );
        assert_eq!(r.cardinality.as_deref(), Some("many_to_one"));
        assert_eq!(s.entity_types[1].properties["founded"].prop_type, "date");
        s.validate().unwrap();
    }

    #[test]
    fn rdf11_literal_preservation_and_equivalence() {
        let ttl = r#"@prefix : <http://example.org/lit#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
:s :p1 "x"@en , "x"@EN , "x"@fr , "x@en" , "1" , "1"^^xsd:string , "1"^^xsd:integer , "1"^^<http://www.w3.org/2001/XMLSchema#integer> .
"#;
        let triples = parse_terms(ttl).unwrap();
        let objs: Vec<&Term> = triples.iter().map(|(_, _, o)| o).collect();
        assert_eq!(objs.len(), 8);
        let (x_en, x_en_up, x_fr, x_at_en, one_plain, one_str, one_int_pn, one_int_iri) = (
            objs[0], objs[1], objs[2], objs[3], objs[4], objs[5], objs[6], objs[7],
        );

        // RDF 1.1 equivalence rules:
        assert_eq!(x_en, x_en_up, "language tags are case-insensitive");
        assert_ne!(x_en, x_fr, "different language tags are distinct");
        assert_ne!(x_at_en, x_en, "plain literal 'x@en' != 'x'@en");
        assert_eq!(one_plain, one_str, "plain string == xsd:string");
        assert_ne!(one_int_pn, one_str, "xsd:integer != xsd:string");
        assert_ne!(one_int_pn, one_plain, "xsd:integer != plain string");
        assert_eq!(
            one_int_pn, one_int_iri,
            "prefixed and full IRI xsd:integer match"
        );

        // HashSet deduplication obeys the same RDF 1.1 equivalence.
        let mut set = HashSet::new();
        for o in &objs {
            set.insert((*o).clone());
        }
        assert_eq!(set.len(), 5);

        // Public `parse_triples` keeps its existing plain-string return shape.
        let plain = parse_triples(ttl).unwrap();
        assert_eq!(plain[0].2, "x");
        assert_eq!(plain[6].2, "1");
    }

    #[test]
    fn typed_one_of_infers_xsd_property_type() {
        let ttl = r#"@prefix : <http://example.org/t#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
:Item a owl:Class .
:rating a owl:DatatypeProperty ;
  rdfs:domain :Item ;
  rdfs:range [ a rdfs:Datatype ; owl:oneOf ("1"^^xsd:integer "2"^^xsd:integer "3"^^xsd:integer) ] .
:weight a owl:DatatypeProperty ;
  rdfs:domain :Item ;
  rdfs:range [ a rdfs:Datatype ; owl:oneOf ("1.5"^^xsd:decimal "2.5"^^xsd:decimal) ] .
:active a owl:DatatypeProperty ;
  rdfs:domain :Item ;
  rdfs:range [ a rdfs:Datatype ; owl:oneOf ("true"^^xsd:boolean "false"^^xsd:boolean) ] .
:mixed a owl:DatatypeProperty ;
  rdfs:domain :Item ;
  rdfs:range [ a rdfs:Datatype ; owl:oneOf ("1"^^xsd:integer "two"^^xsd:string) ] .
"#;
        let (s, w) = schema_from_turtle_with_warnings(ttl).unwrap();
        assert!(w.is_empty(), "{w:?}");
        let item = &s.entity_types[0];
        assert_eq!(item.properties["rating"].prop_type, "integer");
        assert_eq!(
            item.properties["rating"].enum_values,
            Some(vec!["1".into(), "2".into(), "3".into()])
        );
        assert_eq!(item.properties["weight"].prop_type, "number");
        assert_eq!(item.properties["active"].prop_type, "boolean");
        assert_eq!(item.properties["mixed"].prop_type, "string");
    }

    #[test]
    fn text_of_prefers_untagged_or_english_literals() {
        let ttl = r#"@prefix : <http://example.org/lang#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:Wine a owl:Class ;
  rdfs:comment "Vin"@fr , "Wine beverage"@EN , "Wein"@de .
:Cheese a owl:Class ;
  rdfs:comment "Fromage"@fr , "Käse"@de .
:Bread a owl:Class ;
  rdfs:label "Pain"@fr , "Loaf of bread" .
:Salt a owl:Class ;
  rdfs:label "Salt" .
"#;
        let s = schema_from_turtle(ttl).unwrap();
        let by = |n: &str| {
            s.entity_types
                .iter()
                .find(|e| e.name == n)
                .unwrap()
                .description
                .clone()
        };
        assert_eq!(by("Wine").as_deref(), Some("Wine beverage"));
        assert_eq!(by("Cheese").as_deref(), Some("Fromage"));
        assert_eq!(by("Bread").as_deref(), Some("Loaf of bread"));
        // A label that only repeats the name is no description.
        assert_eq!(by("Salt"), None);
    }

    #[test]
    fn class_level_one_of_and_empty_one_of_warning() {
        let ttl = r#"@prefix : <http://example.org/wine#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:Dry rdfs:label "Sec"@fr , "Dry"@en .
:WineSugar a owl:Class ;
  owl:oneOf (:Dry :OffDry :Sweet :Dry) .
:WineColor a owl:Class ;
  owl:equivalentClass [ a owl:Class ; owl:oneOf (:Red :White :Rose) ] .
:WineBody a owl:Class ;
  rdfs:subClassOf [ a owl:Class ; owl:oneOf (:Light :Medium :Full) ] .
:Impossible a owl:Class ;
  owl:oneOf () .
"#;
        let (s, w) = schema_from_turtle_with_warnings(ttl).unwrap();
        let names_of = |c: &str| {
            s.entity_types
                .iter()
                .find(|e| e.name == c)
                .unwrap()
                .properties["name"]
                .enum_values
                .clone()
        };
        assert_eq!(
            names_of("WineSugar"),
            Some(vec!["Dry".into(), "OffDry".into(), "Sweet".into()])
        );
        assert_eq!(
            names_of("WineColor"),
            Some(vec!["Red".into(), "White".into(), "Rose".into()])
        );
        assert_eq!(
            names_of("WineBody"),
            Some(vec!["Light".into(), "Medium".into(), "Full".into()])
        );
        assert_eq!(names_of("Impossible"), None);
        assert!(
            w.iter()
                .any(|m| m.contains("owl:oneOf") && m.contains("Impossible")),
            "empty owl:oneOf () must produce a warning, got {w:?}"
        );
    }

    #[test]
    fn property_rules_are_read_once_and_unknown_members_stay_unread() {
        let ttl = r#"@prefix : <http://ex.org/k#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:P a owl:Class .
:p a owl:ObjectProperty , owl:AsymmetricProperty ; rdfs:domain :P ;
    owl:propertyDisjointWith :q .
:p a owl:AsymmetricProperty .
:q a owl:ObjectProperty ; rdfs:domain :P ; owl:propertyDisjointWith :p .
:r a owl:ObjectProperty ; rdfs:domain :P ;
    owl:propertyChainAxiom ( :p :q ) , ( :p :q ) , ( :p ) .
[] a owl:AllDisjointProperties ; owl:members ( :p :r :ghost ) .
"#;
        let (s, w) = schema_from_turtle_with_warnings(ttl).unwrap();
        s.validate().unwrap();
        let asym = s
            .constraints
            .iter()
            .filter(|c| c.kind == "asymmetric")
            .count();
        assert_eq!(asym, 1, "{:?}", s.constraints);
        let chains: Vec<_> = s
            .constraints
            .iter()
            .filter(|c| c.kind == "property_chain")
            .collect();
        assert_eq!(chains.len(), 1, "{:?}", s.constraints);
        assert!(s.are_relations_disjoint("P", "Q"));
        assert!(
            !s.are_relations_disjoint("P", "R"),
            "partly unknown members"
        );
        // A one-item chain and the members list with `ghost` are reported, not dropped.
        assert!(
            w.iter()
                .any(|x| x.contains("propertyChainAxiom") && x.contains("( p )")),
            "{w:?}"
        );
        assert!(
            w.iter().any(|x| x.contains("AllDisjointProperties")),
            "{w:?}"
        );
        assert!(
            !w.iter().any(|x| x.contains("propertyDisjointWith")),
            "{w:?}"
        );
        assert!(!w.iter().any(|x| x.contains("Asymmetric")), "{w:?}");
    }

    #[test]
    fn obo_labels_name_terms_and_the_index_keeps_file_order() {
        let ttl = r#"
@prefix obo: <http://purl.obolibrary.org/obo/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix oio: <http://www.geneontology.org/formats/oboInOwl#> .
obo:CL_0000000 a owl:Class ; rdfs:label "cell" ; rdfs:comment "a comment" ;
    obo:IAO_0000115 "the definition" ; oio:hasNarrowSynonym "n" ; oio:hasExactSynonym "e" .
obo:GO_0005623 a owl:Class ; rdfs:label "cell" .
obo:CL_0000001 a owl:Class ; rdfs:subClassOf obo:CL_0000000 .
"#;
        let triples = parse_terms(ttl).unwrap();
        let idx = Index::new(&triples);
        let cell = Term::Iri("http://purl.obolibrary.org/obo/CL_0000000".into());
        let order: Vec<String> = idx.about(&cell).map(|(_, p, _)| local_name(p)).collect();
        assert_eq!(
            order,
            [
                "type",
                "label",
                "comment",
                "IAO_0000115",
                "hasNarrowSynonym",
                "hasExactSynonym"
            ]
        );
        let (s, _) = schema_from_triples(triples.clone(), "Turtle").unwrap();
        let names: Vec<&str> = s.entity_types.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Cell", "Cell_GO_0005623", "CL_0000001"]);
        let c = &s.entity_types[0];
        assert_eq!(c.description.as_deref(), Some("the definition"));
        // An exact synonym names the term; a narrow one is kept apart, not related.
        assert_eq!(c.synonyms, ["e"]);
        assert!(c.related_synonyms.is_empty());
        assert_eq!(c.narrow_synonyms, ["n"]);
        assert!(c.broad_synonyms.is_empty());
        assert_eq!(c.label.as_deref(), Some("cell"));
        assert_eq!(s.entity_types[2].subclass_of.as_deref(), Some("Cell"));
        assert!(is_obo_iri("http://purl.obolibrary.org/obo/BFO_0000050"));
        assert!(!is_obo_iri("http://example.org/obo#CL_1"));
        for numbered in [
            "http://hu.test/nci#NCI_C12727",
            "http://mo.test/obo/MA_0000001",
            "http://ex.org/x#C12727",
            "http://ex.org/x#12727",
        ] {
            assert!(is_numbered_iri(numbered), "{numbered}");
        }
        for word in [
            "http://ex.org/x#Person",
            "http://ex.org/x#Q42",
            "http://ex.org/x#Person2",
            "http://ex.org/x#has_part",
        ] {
            assert!(!is_numbered_iri(word), "{word}");
        }
        assert_eq!(
            label_type_name("CD4-positive, alpha-beta T cell"),
            "CD4PositiveAlphaBetaTCell"
        );
    }
}
