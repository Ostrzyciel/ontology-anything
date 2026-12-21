//! What business tables hold besides records, read the same way with and without a schema
//! ([`super::table_induce`] and `pipeline::schema_driven::record_table`):
//!
//! * **Total rows** (`Total`, `Subtotal`, `Average`, `합계`, `平均`, ...) are no entities when
//!   their other cells are numbers and the row closes the table, or when its numbers are the
//!   sum or mean of the rows above. A company called `Total` in the middle of the table,
//!   next to a city, stays a record.
//! * **Footnote rows** (`※ ...`, `Note: ...`, `출처: ...`) after the last record are no
//!   entities either. Both are reported, never dropped silently ([`left_out_warning`]).
//! * **Formatted numbers**: `1,200,000`, `$1,234.56`, `₩1,200,000`, `12.5%`, `(20)` and a
//!   decimal comma read as numbers when the whole column is written one way
//!   ([`number_format`]), and the currency or `%` becomes the column's unit.

use std::collections::BTreeMap;

use crate::pipeline::grounded_v2::structured::Cell;
use crate::pipeline::schema_driven::{decimal_comma_column, read_number};
use crate::schema::units::{self, Dim, Unit};

/// Values a sheet writes for "no value" next to numbers; never read as one.
const EMPTY_MARKS: &[&str] = &[
    "-", "--", "—", "–", "?", "..", "...", "NA", "N/A", "n/a", "n.a.", "N.A.", "null", "NULL",
    "None", "nan", "NaN", "#N/A", "\\N", "x", "X", "*",
];

/// Labels of a row that sums up the rows above it, folded (see [`fold`]).
const TOTAL_LABELS: &[&str] = &[
    "total",
    "totals",
    "grandtotal",
    "subtotal",
    "sum",
    "average",
    "avg",
    "mean",
    "합계",
    "소계",
    "총계",
    "총합계",
    "평균",
    "계",
    "合計",
    "小計",
    "総計",
    "總計",
    "总计",
    "合计",
    "小计",
    "平均",
];

/// Marks a footnote starts with, before any text.
const FOOTNOTE_SYMBOLS: &[&str] = &["※", "*", "†", "‡", "주)", "주）"];
/// Words a footnote starts with, followed by `:`.
const FOOTNOTE_WORDS: &[&str] = &[
    "note",
    "notes",
    "nb",
    "source",
    "sources",
    "unit",
    "units",
    "주",
    "출처",
    "자료",
    "단위",
    "비고",
    "注",
    "注記",
    "備考",
    "出典",
    "出所",
    "单位",
    "單位",
    "来源",
    "資料來源",
    "备注",
];

/// Currency symbols and codes, and the unit they stand for.
const UNITS: &[(&str, &str)] = &[
    ("US$", "USD"),
    ("$", "USD"),
    ("USD", "USD"),
    ("₩", "KRW"),
    ("￦", "KRW"),
    ("원", "KRW"),
    ("KRW", "KRW"),
    ("€", "EUR"),
    ("EUR", "EUR"),
    ("£", "GBP"),
    ("GBP", "GBP"),
    ("¥", "JPY"),
    ("￥", "JPY"),
    ("円", "JPY"),
    ("JPY", "JPY"),
    ("元", "CNY"),
    ("CNY", "CNY"),
    ("RMB", "CNY"),
    ("%", "%"),
];

/// Most rows kept as a possible end of the table; a longer run of total-like or
/// footnote-like rows is records.
const MAX_TAIL: usize = 64;

/// Lower-case letters and digits only: `Grand Total` -> `grandtotal`.
fn fold(s: &str) -> String {
    crate::ir::nfc(s)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// `Total`, `Grand total`, `Subtotal`, `Sum`, `Average`, `Mean`, `합계`, `소계`, `총계`,
/// `평균`, `계`, `合計`, `小計`, `総計`, `平均`, `总计`.
pub fn is_total_label(v: &str) -> bool {
    let f = fold(v);
    TOTAL_LABELS.contains(&f.as_str())
        || (f.starts_with("total") && f.len() <= 12)
        || f.starts_with("subtotal")
}

/// True when `v` starts the way a footnote does: `※`, `*`, `†`, `주)`, or `Note:`,
/// `Source:`, `출처:`, `단위:` and the like. `strong` leaves out `*`, which also marks
/// starred names.
fn footnote_start(v: &str, strong: bool) -> bool {
    let t = v.trim_start().trim_start_matches(['(', '[', '（']);
    if FOOTNOTE_SYMBOLS
        .iter()
        .any(|s| t.starts_with(s) && (!strong || *s != "*"))
    {
        return t.chars().count() > 1;
    }
    let Some(at) = t.find([':', '：']) else {
        return false;
    };
    let word = t[..at].trim().to_lowercase();
    FOOTNOTE_WORDS.contains(&word.as_str())
}

/// The unit written in a title or footnote: `(단위: 천원)` -> `천원`, `Unit: USD thousands`
/// -> `USD thousands`. Numbers are never scaled by a word such as `천`; a unit of
/// [`crate::schema::units`] (`(단위: g)`) converts the table's quantities.
pub fn stated_unit(text: &str) -> Option<String> {
    let at = text.char_indices().find_map(|(i, _)| {
        ["단위", "units", "unit", "单位", "單位"]
            .iter()
            .find_map(|w| {
                text.get(i..i + w.len())
                    .filter(|s| s.eq_ignore_ascii_case(w))
                    .map(|_| i + w.len())
            })
    })?;
    let rest = text[at..].trim_start();
    let unit = rest.strip_prefix([':', '：', '=']).unwrap_or(rest);
    let unit = unit
        .split([')', '）', ']', ',', ';', '\n'])
        .next()
        .unwrap_or("")
        .trim()
        .trim_end_matches('.');
    (!unit.is_empty() && unit.chars().count() <= 24).then(|| unit.to_string())
}

/// The unit a header names in brackets: `Price (USD)` -> `USD`, `매출액(원)` -> `KRW`,
/// `Discount [%]` -> `%`. Only units of [`UNITS`]; a physical unit such as `Weight (kg)`
/// is read by [`measure_format`].
pub fn header_unit(header: &str) -> Option<&'static str> {
    let t = header.trim();
    let open = t.rfind(['(', '[', '（'])?;
    let inner = t[open..]
        .trim_start_matches(['(', '[', '（'])
        .trim_end_matches([')', ']', '）'])
        .trim();
    UNITS
        .iter()
        .find(|(s, _)| inner.eq_ignore_ascii_case(s))
        .map(|(_, u)| *u)
}

/// A number as a sheet writes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Written {
    pub value: f64,
    /// `USD`, `KRW`, `%`, ... when a symbol or code stands beside the digits.
    pub unit: Option<&'static str>,
    /// Written with a decimal mark (`99.00`, `2,5`).
    pub fraction: bool,
    /// Written with a mark plain digits lack: grouping, a unit, `%` or brackets.
    pub formatted: bool,
}

/// Strips one unit of [`UNITS`] from the start or end of `s`.
fn strip_unit(s: &str) -> (&str, Option<&'static str>) {
    for (sym, unit) in UNITS {
        if let Some(rest) = s.strip_prefix(sym) {
            return (rest.trim_start(), Some(unit));
        }
        if let Some(rest) = s.strip_suffix(sym) {
            return (rest.trim_end(), Some(unit));
        }
    }
    (s, None)
}

/// A number as written, split from what stands around its digits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Affixed<'a> {
    /// What is left between the marks: digits, or whatever else the value holds.
    pub body: &'a str,
    pub negative: bool,
    /// Accounting brackets: `(500)`.
    pub bracketed: bool,
    pub unit: Option<&'static str>,
}

/// Peels a sign (`+`, `-`, `−`, and `△`/`▲`, the negative marks of Korean and Japanese
/// accounts), accounting brackets and one currency or `%` of [`UNITS`] off `v`, in any
/// order (`-$5`, `$-5`, `$(75.00)`, `(₩500)`). One of each at most: a second sign or
/// bracket stays in the body, so `(-5)` and `--5` read as no number. Both readers of a
/// number cell, with and without a schema, share it, so they agree on `(500)` and `−500`.
pub(crate) fn split_affixes(v: &str) -> Affixed<'_> {
    let mut s = v.trim();
    let (mut negative, mut bracketed, mut signed) = (false, false, false);
    let mut unit = None;
    loop {
        if !bracketed && !signed {
            if let Some(inner) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
                s = inner.trim();
                bracketed = true;
                negative = true;
                continue;
            }
        }
        if !signed && !bracketed {
            if let Some(r) = s.strip_prefix(['-', '−', '△', '▲']) {
                s = r.trim_start();
                signed = true;
                negative = true;
                continue;
            }
            if let Some(r) = s.strip_prefix('+') {
                s = r.trim_start();
                signed = true;
                continue;
            }
        }
        if unit.is_none() {
            let (rest, u) = strip_unit(s);
            if u.is_some() {
                s = rest;
                unit = u;
                continue;
            }
        }
        break;
    }
    Affixed {
        body: s,
        negative,
        bracketed,
        unit,
    }
}

/// Reads `1,200,000`, `$1,234.56`, `-$5`, `₩1,200,000`, `1,200,000원`, `USD 1,200`,
/// `12.5%` (12.5), `(20)` and `△20` (-20) and, with `decimal_comma`, `1.234,5`. `None`
/// for anything else, such as a date, an identifier with a leading zero or text.
pub fn read_written(v: &str, decimal_comma: bool) -> Option<Written> {
    let Affixed {
        body: s,
        negative,
        bracketed,
        unit,
    } = split_affixes(v);
    let mut formatted = bracketed || unit.is_some();
    let digits_start = s
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit() || c == '.');
    if !digits_start
        || !s.ends_with(|c: char| c.is_ascii_digit())
        || !s
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | ','))
    {
        return None;
    }
    // `007`, `01.5` are codes, not numbers.
    let whole = s.split(['.', ',']).next().unwrap_or("");
    if whole.len() > 1 && whole.starts_with('0') {
        return None;
    }
    let (n, _) = read_number(s, decimal_comma)?;
    let fraction = if decimal_comma {
        s.contains(',')
    } else {
        s.contains('.')
    };
    formatted |= s.contains(',') || decimal_comma;
    Some(Written {
        value: if negative { -n } else { n },
        unit,
        fraction,
        formatted,
    })
}

/// How a column of formatted numbers is read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NumberFormat {
    /// Every value is a whole number written without a decimal mark.
    pub integer: bool,
    pub unit: Option<&'static str>,
    pub decimal_comma: bool,
    /// A column of physical quantities ([`measure_format`]): every value is converted to
    /// `to`, a bare number read in `bare` (the header's or title's unit).
    pub measure: Option<MeasureFormat>,
}

/// How a column of quantities is converted to one unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeasureFormat {
    pub bare: &'static Unit,
    pub to: &'static Unit,
}

impl NumberFormat {
    /// The JSON number of a cell of this column, or `None` when it does not read so.
    pub fn value(&self, v: &str) -> Option<serde_json::Value> {
        let n = match self.measure {
            Some(m) => {
                let w = units::read_measure(v, self.decimal_comma)?;
                let from = match w.unit {
                    Some(u) => units::lookup(u)?,
                    None => m.bare,
                };
                from.convert(w.value, m.to)?
            }
            None => read_written(v, self.decimal_comma)?.value,
        };
        if self.integer && n.fract() == 0.0 && n.abs() < 9.0e15 {
            return Some(serde_json::Value::from(n as i64));
        }
        serde_json::Number::from_f64(n).map(serde_json::Value::Number)
    }
}

/// A unit a column can be converted in: a physical one, not a currency or `%` (those stay
/// as [`number_format`] reads them).
fn physical(u: &'static Unit) -> Option<&'static Unit> {
    (!matches!(u.dim, Dim::Currency | Dim::Ratio)).then_some(u)
}

/// True when every value of a column is a number with a known unit beside it (`1.5 t`,
/// `3 m`, `$5`) or a bare number, and at least one writes a unit: a column of quantities,
/// which never names its rows, even when its units differ in dimension.
pub fn quantities<'a>(values: impl Iterator<Item = &'a str>) -> bool {
    let mut unit = false;
    for v in values.filter(|v| !is_empty_mark(v)) {
        match units::read_measure(v, false) {
            Some(w) => match w.unit {
                Some(u) if units::lookup(u).is_some() => unit = true,
                Some(_) => return false,
                None => {}
            },
            None => return false,
        }
    }
    unit
}

/// The format of a column of physical quantities: values that write a unit beside the
/// digits (`1.5 t`, `300 kg`, `72kg`) or bare numbers under a header or title that names
/// one (`Weight (g)`, `(단위: g)`). Every value is converted to the header's or title's
/// unit, else to the unit the column writes most. `None` when a value is no number, names
/// a unit not known, or the units span more than one dimension (`2 m` beside `3 kg`):
/// such a column is not made a number. `stated` is the title's unit, used only when the
/// caller allows it for the column.
pub fn measure_format<'a>(
    header: &str,
    values: impl Iterator<Item = &'a str> + Clone,
    stated: Option<&str>,
) -> Option<(NumberFormat, &'static str)> {
    let header_u = units::header_unit(header).and_then(physical);
    let stated_u = stated.and_then(units::lookup).and_then(physical);
    let real = values.filter(|v| !is_empty_mark(v));
    let decimal_comma = decimal_comma_column(real.clone());
    // Per unit written in a cell, in order of first use: how often.
    let mut seen: Vec<(&'static Unit, usize)> = Vec::new();
    let mut bare = 0usize;
    for v in real.clone() {
        let w = units::read_measure(v, decimal_comma)?;
        match w.unit {
            Some(text) => {
                let u = physical(units::lookup(text)?)?;
                match seen.iter_mut().find(|(s, _)| std::ptr::eq(*s, u)) {
                    Some((_, n)) => *n += 1,
                    None => seen.push((u, 1)),
                }
            }
            None => bare += 1,
        }
    }
    let most = seen
        .iter()
        .fold(None::<(&'static Unit, usize)>, |best, &(u, n)| match best {
            Some((_, b)) if b >= n => best,
            _ => Some((u, n)),
        })
        .map(|(u, _)| u);
    let to = header_u.or(stated_u).or(most)?;
    if seen.iter().any(|(u, _)| u.dim != to.dim) || (bare + seen.len() == 0) {
        return None;
    }
    // Bare numbers beside written units and no header unit: read in the column's unit.
    let bare_unit = header_u.or(stated_u).unwrap_or(to);
    let fmt = NumberFormat {
        integer: true,
        unit: None,
        decimal_comma,
        measure: Some(MeasureFormat {
            bare: bare_unit,
            to,
        }),
    };
    let mut integer = true;
    for v in real {
        let n = fmt.value(v)?;
        integer &= n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.fract() == 0.0);
    }
    Some((NumberFormat { integer, ..fmt }, to.symbol))
}

/// True for a value a sheet writes where no number is.
pub fn is_empty_mark(v: &str) -> bool {
    EMPTY_MARKS.contains(&v.trim())
}

/// The format of a column whose values are all numbers written one way, with at least one
/// formatted (`1,200`, `$5`, `12%`, `(20)`, `2,5`): one unit or none for all, one decimal
/// mark. Values in [`EMPTY_MARKS`] are skipped. `None` when any value reads otherwise,
/// currencies are mixed, or no value is formatted (plain numbers are typed as before).
pub fn number_format<'a>(values: impl Iterator<Item = &'a str> + Clone) -> Option<NumberFormat> {
    let real = values.filter(|v| !is_empty_mark(v));
    let decimal_comma = decimal_comma_column(real.clone());
    let mut unit: Option<Option<&'static str>> = None;
    let (mut any, mut formatted, mut integer) = (false, false, true);
    for v in real {
        let w = read_written(v, decimal_comma)?;
        match unit {
            None => unit = Some(w.unit),
            Some(u) if u != w.unit => return None,
            _ => {}
        }
        any = true;
        formatted |= w.formatted;
        integer &= !w.fraction && w.value.fract() == 0.0;
    }
    (any && formatted).then_some(NumberFormat {
        integer,
        unit: unit.flatten(),
        decimal_comma,
        measure: None,
    })
}

/// Why a row is not a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeftOut {
    Total,
    /// A footnote; its first cell.
    Footnote(String),
}

/// Finds the total and footnote rows of a table, one row at a time, keeping only per-column
/// sums and the rows that may close the table.
#[derive(Debug, Default)]
pub struct RowScan {
    next: usize,
    data_rows: usize,
    /// Most filled cells of a record: a footnote stands alone beside wider records.
    widest: usize,
    /// Per column: sum and count of the numbers since the last total row, and overall.
    block: Vec<(f64, usize)>,
    all: Vec<(f64, usize)>,
    /// Rows since the last record that may close the table.
    tail: Vec<(usize, LeftOut)>,
    proven: Vec<usize>,
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 0.005 * a.abs().max(b.abs()) + 0.01
}

impl RowScan {
    /// Looks at the next row (rows are numbered from 0 in the order given).
    pub fn push(&mut self, row: &[Option<Cell>]) {
        let i = self.next;
        self.next += 1;
        let mut filled = row
            .iter()
            .enumerate()
            .filter_map(|(j, c)| c.as_ref().map(|c| (j, c)));
        let Some((_, label)) = filled.next() else {
            return;
        };
        let rest: Vec<(usize, &Cell)> = filled.collect();
        if self.widest > 1 + rest.len()
            && footnote_start(&label.value, !rest.is_empty())
            && rest
                .iter()
                .all(|(_, c)| read_written(&c.value, false).is_none())
        {
            self.keep_tail(i, LeftOut::Footnote(label.value.trim().to_string()));
            return;
        }
        let numbers: Vec<(usize, f64)> = rest
            .iter()
            .filter_map(|(j, c)| read_written(&c.value, false).map(|w| (*j, w.value)))
            .collect();
        let totals_like = is_total_label(&label.value)
            && rest
                .iter()
                .all(|(j, c)| is_empty_mark(&c.value) || numbers.iter().any(|(k, _)| k == j));
        if totals_like {
            if self.data_rows > 0 && self.proves(&numbers) {
                self.proven.push(i);
                self.block.iter_mut().for_each(|b| *b = (0.0, 0));
            } else {
                self.keep_tail(i, LeftOut::Total);
            }
            return;
        }
        self.tail.clear();
        self.data_rows += 1;
        self.widest = self.widest.max(1 + rest.len());
        for (j, v) in numbers {
            if self.block.len() <= j {
                self.block.resize(j + 1, (0.0, 0));
                self.all.resize(j + 1, (0.0, 0));
            }
            for acc in [&mut self.block[j], &mut self.all[j]] {
                acc.0 += v;
                acc.1 += 1;
            }
        }
    }

    fn keep_tail(&mut self, i: usize, why: LeftOut) {
        if self.tail.len() < MAX_TAIL {
            self.tail.push((i, why));
        }
    }

    /// True when a number of the row is the sum or the mean of two or more numbers above it.
    fn proves(&self, numbers: &[(usize, f64)]) -> bool {
        numbers.iter().any(|&(j, v)| {
            [self.block.get(j), self.all.get(j)]
                .into_iter()
                .flatten()
                .any(|&(s, n)| n >= 2 && (close(v, s) || close(v, s / n as f64)))
        })
    }

    /// The rows left out, by row number. A table with no record keeps every row.
    pub fn finish(self) -> BTreeMap<usize, LeftOut> {
        let mut out: BTreeMap<usize, LeftOut> = self
            .proven
            .into_iter()
            .map(|i| (i, LeftOut::Total))
            .collect();
        if self.data_rows > 0 {
            out.extend(self.tail);
        }
        out
    }

    /// The rows of an in-memory table left out.
    pub fn over<'a>(
        rows: impl IntoIterator<Item = &'a Vec<Option<Cell>>>,
    ) -> BTreeMap<usize, LeftOut> {
        let mut scan = RowScan::default();
        for r in rows {
            scan.push(r);
        }
        scan.finish()
    }
}

/// Where the left-out rows were and what the footnotes said, for one warning.
#[derive(Debug, Default)]
pub struct LeftOutRows {
    /// `line 7` or `cell A7`, per total row.
    pub totals: Vec<String>,
    /// Place and verbatim text, per footnote row.
    pub footnotes: Vec<(String, String)>,
}

impl LeftOutRows {
    pub fn is_empty(&self) -> bool {
        self.totals.is_empty() && self.footnotes.is_empty()
    }

    /// `table sales: 1 total row (line 7) and 1 footnote row (line 8: "※ VAT excluded") left
    /// out`, or `None` when no row was left out.
    pub fn warning(&self, table: &str) -> Option<String> {
        let rows =
            |n: usize, what: &str| format!("{n} {what} row{}", if n == 1 { "" } else { "s" });
        let mut parts = Vec::new();
        if !self.totals.is_empty() {
            parts.push(format!(
                "{} ({})",
                rows(self.totals.len(), "total"),
                self.totals.join(", ")
            ));
        }
        if !self.footnotes.is_empty() {
            let notes: Vec<String> = self
                .footnotes
                .iter()
                .map(|(at, text)| format!("{at}: {text:?}"))
                .collect();
            parts.push(format!(
                "{} ({})",
                rows(self.footnotes.len(), "footnote"),
                notes.join(", ")
            ));
        }
        (!parts.is_empty()).then(|| format!("table {table}: {} left out", parts.join(" and ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(cells: &[&str]) -> Vec<Option<Cell>> {
        cells
            .iter()
            .map(|v| {
                (!v.is_empty()).then(|| Cell {
                    value: v.to_string(),
                    char_start: 0,
                    char_end: v.chars().count(),
                })
            })
            .collect()
    }

    #[test]
    fn total_labels_in_many_languages() {
        for l in [
            "Total",
            "Grand Total",
            "Subtotal",
            "AVERAGE",
            "Mean",
            "합계",
            "평균",
            "合計",
            "总计",
        ] {
            assert!(is_total_label(l), "{l}");
        }
        assert!(!is_total_label("Totalenergies Holdings Group"));
        assert!(!is_total_label("Acme"));
    }

    #[test]
    fn formatted_numbers_read_with_their_unit() {
        let r = |v| read_written(v, false).map(|w| (w.value, w.unit));
        assert_eq!(r("$1,234.56"), Some((1234.56, Some("USD"))));
        assert_eq!(r("₩1,200,000"), Some((1_200_000.0, Some("KRW"))));
        assert_eq!(r("1,200,000원"), Some((1_200_000.0, Some("KRW"))));
        assert_eq!(r("12.5%"), Some((12.5, Some("%"))));
        assert_eq!(r("(20)"), Some((-20.0, None)));
        assert_eq!(r("-$5"), Some((-5.0, Some("USD"))));
        assert_eq!(r("USD 1,200"), Some((1200.0, Some("USD"))));
        for bad in ["2026-04-01", "007", "1,2,3", "Seoul", "$", "12:30", "1.2.3"] {
            assert_eq!(r(bad), None, "{bad}");
        }
    }

    #[test]
    fn columns_are_numbers_only_when_written_one_way() {
        let f = |v: &[&str]| number_format(v.iter().copied());
        let price = f(&["$1,234.56", "$99.00", "-"]).unwrap();
        assert_eq!((price.integer, price.unit), (false, Some("USD")));
        let stock = f(&["(20)", "150", "1,024"]).unwrap();
        assert_eq!((stock.integer, stock.unit), (true, None));
        assert_eq!(stock.value("(20)"), Some(serde_json::json!(-20)));
        assert!(f(&["$10", "€20"]).is_none());
        assert!(f(&["10", "20"]).is_none());
        let eu = f(&["1.234,5", "2,5"]).unwrap();
        assert!(eu.decimal_comma);
        assert_eq!(eu.value("1.234,5"), Some(serde_json::json!(1234.5)));
    }

    #[test]
    fn trailing_totals_and_footnotes_are_left_out() {
        let rows = [
            row(&["Kim", "Seoul", "1,200,000"]),
            row(&["Total", "Paris", "energy"]),
            row(&["Lee", "Busan", "980,000"]),
            row(&["합계", "", "2,180,000"]),
            row(&["※ 매출액은 부가세 별도", "", ""]),
        ];
        let out = RowScan::over(&rows);
        assert_eq!(out.len(), 2);
        assert_eq!(out[&3], LeftOut::Total);
        assert!(matches!(&out[&4], LeftOut::Footnote(t) if t.starts_with('※')));
        // A subtotal in the middle is a total only when its numbers add up.
        let rows = [
            row(&["a", "10"]),
            row(&["b", "20"]),
            row(&["Subtotal", "30"]),
            row(&["c", "5"]),
            row(&["Sum", "7"]),
            row(&["d", "1"]),
        ];
        let out = RowScan::over(&rows);
        assert_eq!(out.keys().copied().collect::<Vec<_>>(), [2]);
        // A table of footnote-like rows only keeps them.
        assert!(RowScan::over(&[row(&["* a"]), row(&["* b"])]).is_empty());
    }

    #[test]
    fn units_from_titles_and_headers() {
        assert_eq!(
            stated_unit("2026 매출 (단위: 천원)").as_deref(),
            Some("천원")
        );
        assert_eq!(
            stated_unit("Unit: USD thousands").as_deref(),
            Some("USD thousands")
        );
        assert_eq!(stated_unit("Quarterly report"), None);
        assert_eq!(header_unit("매출액(원)"), Some("KRW"));
        assert_eq!(header_unit("Price (USD)"), Some("USD"));
        assert_eq!(header_unit("Weight (kg)"), None);
    }
}
