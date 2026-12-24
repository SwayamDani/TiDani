//! Column type inference: evidence from every value of a column is gathered
//! in one pass, then one decision is made per column, never per row. Every
//! decision that could change an answer comes back as a warning.

use duckdb::types::{TimeUnit, Value};
use serde::{Deserialize, Serialize};

use crate::lex::{self, DateLex, DateOrder, SepEvidence};
use crate::read::Cell;

/// The shape of one cell, for layout decisions (headers, totals, table ends).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// Nothing.
    Blank,
    /// A placeholder for "no value" (`n/a`, `-`) or an error cell.
    Null,
    /// Text that is not a number, date or boolean.
    Text,
    /// A number (a workbook number or text that lexes as one).
    Number,
    /// A date or date-time.
    Date,
    /// A boolean.
    Bool,
}

/// The shape of `cell`.
pub fn shape(cell: &Cell) -> Shape {
    match cell {
        Cell::Empty => Shape::Blank,
        Cell::Error(_) => Shape::Null,
        Cell::Number(_) => Shape::Number,
        Cell::Bool(_) => Shape::Bool,
        Cell::DateTime { .. } => Shape::Date,
        Cell::Text(s) => {
            let t = s.trim();
            if t.is_empty() {
                Shape::Blank
            } else if lex::is_null_marker(t) {
                Shape::Null
            } else if lex::lex_number(t).is_some() {
                Shape::Number
            } else if lex::lex_date(t).is_some() {
                Shape::Date
            } else if lex::lex_bool(t).is_some() {
                Shape::Bool
            } else {
                Shape::Text
            }
        }
    }
}

/// A stored column type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColType {
    /// 64-bit integer.
    Integer,
    /// 64-bit float.
    Double,
    /// Boolean.
    Boolean,
    /// Calendar date.
    Date,
    /// Date and time, no zone.
    Timestamp,
    /// Text.
    Text,
}

impl ColType {
    /// The DuckDB type name.
    pub fn sql(&self) -> &'static str {
        match self {
            ColType::Integer => "BIGINT",
            ColType::Double => "DOUBLE",
            ColType::Boolean => "BOOLEAN",
            ColType::Date => "DATE",
            ColType::Timestamp => "TIMESTAMP",
            ColType::Text => "VARCHAR",
        }
    }
}

/// How a column's cells are converted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conversion {
    /// `,` is the decimal separator.
    pub comma_decimal: bool,
    /// Order for `a/b/y` dates.
    pub date_order: DateOrder,
}

/// Defaults for decisions the data cannot settle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InferOptions {
    /// `03/04/2031` with no day above 12 anywhere in the column.
    pub ambiguous_date_order: DateOrder,
    /// `1,234` with no value proving the separator: `false` reads 1234.
    pub ambiguous_comma_is_decimal: bool,
}

impl Default for InferOptions {
    fn default() -> Self {
        InferOptions { ambiguous_date_order: DateOrder::DayFirst, ambiguous_comma_is_decimal: false }
    }
}

/// Evidence gathered over one column.
#[derive(Debug, Clone, Default)]
pub struct ColAcc {
    blanks: u64,
    markers: u64,
    marker_examples: Vec<String>,
    errors: u64,
    error_examples: Vec<String>,
    n_num: u64,
    native_num: u64,
    native_nonintegral: bool,
    ev_dot: u64,
    ev_comma: u64,
    amb_comma: u64,
    amb_dot: u64,
    amb_comma_example: Option<String>,
    amb_dot_example: Option<String>,
    nonintegral_dot: bool,
    nonintegral_comma: bool,
    big: bool,
    currencies: std::collections::BTreeSet<String>,
    n_percent: u64,
    percent_example: Option<String>,
    n_date: u64,
    n_amb_date: u64,
    amb_date_example: Option<String>,
    df_evidence: u64,
    mf_evidence: u64,
    df_example: Option<String>,
    mf_example: Option<String>,
    invalid_df: u64,
    invalid_mf: u64,
    two_digit_years: u64,
    has_time: bool,
    n_bool: u64,
    yesno: bool,
    n_text: u64,
    text_examples: Vec<String>,
}

fn keep(v: &mut Vec<String>, s: &str) {
    if v.len() < 3 && !v.iter().any(|x| x == s) {
        v.push(s.chars().take(40).collect());
    }
}

impl ColAcc {
    /// Count one cell.
    pub fn add(&mut self, cell: &Cell) {
        match cell {
            Cell::Empty => self.blanks += 1,
            Cell::Error(e) => {
                self.errors += 1;
                keep(&mut self.error_examples, e);
            }
            Cell::Number(f) => {
                self.n_num += 1;
                self.native_num += 1;
                if f.fract() != 0.0 {
                    self.native_nonintegral = true;
                }
                if f.abs() >= 9.0e15 {
                    self.big = true;
                }
            }
            Cell::Bool(_) => self.n_bool += 1,
            Cell::DateTime { micros, .. } => {
                self.n_date += 1;
                self.has_time |= *micros != 0;
            }
            Cell::Text(s) => self.add_text(s.trim()),
        }
    }

    fn add_text(&mut self, t: &str) {
        if t.is_empty() {
            self.blanks += 1;
            return;
        }
        if lex::is_null_marker(t) {
            self.markers += 1;
            keep(&mut self.marker_examples, t);
            return;
        }
        if let Some(n) = lex::lex_number(t) {
            self.n_num += 1;
            match n.evidence {
                SepEvidence::Dot => self.ev_dot += 1,
                SepEvidence::Comma => self.ev_comma += 1,
                SepEvidence::AmbiguousComma => {
                    self.amb_comma += 1;
                    self.amb_comma_example.get_or_insert_with(|| t.to_string());
                }
                SepEvidence::AmbiguousDot => {
                    self.amb_dot += 1;
                    self.amb_dot_example.get_or_insert_with(|| t.to_string());
                }
                SepEvidence::None => {}
            }
            for (comma, flag) in [(false, &mut self.nonintegral_dot), (true, &mut self.nonintegral_comma)] {
                match n.value(comma) {
                    Some(v) => {
                        if !v.integral {
                            *flag = true;
                        }
                        if v.value.abs() >= 9.0e15 {
                            self.big = true;
                        }
                    }
                    None => *flag = true,
                }
            }
            if let Some(c) = &n.currency {
                self.currencies.insert(c.clone());
            }
            if n.percent {
                self.n_percent += 1;
                self.percent_example.get_or_insert_with(|| t.to_string());
            }
            return;
        }
        if let Some(d) = lex::lex_date(t) {
            self.n_date += 1;
            self.has_time |= d.time().is_some();
            if let DateLex::Ambiguous { a, b, two_digit_year, .. } = d {
                self.n_amb_date += 1;
                self.amb_date_example.get_or_insert_with(|| t.to_string());
                if two_digit_year {
                    self.two_digit_years += 1;
                }
                if a > 12 {
                    self.df_evidence += 1;
                    self.df_example.get_or_insert_with(|| t.to_string());
                }
                if b > 12 {
                    self.mf_evidence += 1;
                    self.mf_example.get_or_insert_with(|| t.to_string());
                }
                if d.ymd(DateOrder::DayFirst).is_none() {
                    self.invalid_df += 1;
                }
                if d.ymd(DateOrder::MonthFirst).is_none() {
                    self.invalid_mf += 1;
                }
            }
            return;
        }
        if let Some((_, yesno)) = lex::lex_bool(t) {
            self.n_bool += 1;
            self.yesno |= yesno;
            return;
        }
        self.n_text += 1;
        keep(&mut self.text_examples, t);
    }

    /// Values that are neither blank, placeholder nor error.
    pub fn values(&self) -> u64 {
        self.n_num + self.n_date + self.n_bool + self.n_text
    }

    /// The column holds numbers only (so far).
    pub fn is_numeric(&self) -> bool {
        self.n_num > 0 && self.n_num == self.values()
    }

    /// The column's established shape, if all its values so far share one.
    pub fn settled_shape(&self) -> Option<Shape> {
        let v = self.values();
        if v == 0 {
            None
        } else if self.n_num == v {
            Some(Shape::Number)
        } else if self.n_date == v {
            Some(Shape::Date)
        } else if self.n_bool == v {
            Some(Shape::Bool)
        } else if self.n_text == v {
            Some(Shape::Text)
        } else {
            None
        }
    }

    /// Decide the column's type. `name` labels the warnings.
    pub fn decide(&self, name: &str, opts: &InferOptions) -> Decision {
        let mut w = Vec::new();
        let mut unit = None;
        let values = self.values();
        let mut conv = Conversion { comma_decimal: false, date_order: opts.ambiguous_date_order };
        let ty = if values == 0 {
            ColType::Text
        } else if self.n_num == values && !(self.ev_dot > 0 && self.ev_comma > 0) && self.currencies.len() <= 1 {
            conv.comma_decimal = self.ev_comma > 0 || (self.ev_dot == 0 && opts.ambiguous_comma_is_decimal);
            if !conv.comma_decimal && self.amb_comma > 0 {
                w.push(format!(
                    "{name}: values like '{}' read with ',' as a thousands separator; no value in the column proves which separator is decimal",
                    self.amb_comma_example.as_deref().unwrap_or("1,234")
                ));
            }
            if conv.comma_decimal && self.amb_dot > 0 {
                w.push(format!(
                    "{name}: values like '{}' read with '.' as a thousands separator, because other values use ',' as the decimal separator",
                    self.amb_dot_example.as_deref().unwrap_or("1.234")
                ));
            }
            if conv.comma_decimal && self.ev_comma == 0 {
                w.push(format!("{name}: ',' assumed to be the decimal separator (setting); no value proves it"));
            }
            if let Some(c) = self.currencies.iter().next() {
                unit = Some(c.clone());
            }
            if self.n_percent > 0 {
                unit = Some("%".into());
                let mut s = format!(
                    "{name}: percentages stored as the number before the % sign ('{}' is stored as {})",
                    self.percent_example.as_deref().unwrap_or("30%"),
                    self.percent_example
                        .as_deref()
                        .and_then(lex::lex_number)
                        .and_then(|n| n.value(conv.comma_decimal))
                        .map(|v| v.value.to_string())
                        .unwrap_or_else(|| "30".into())
                );
                if self.n_percent < self.n_num {
                    s.push_str(&format!("; {} values had no % sign", self.n_num - self.n_percent));
                }
                w.push(s);
            }
            let nonintegral = self.native_nonintegral
                || if conv.comma_decimal { self.nonintegral_comma } else { self.nonintegral_dot };
            if nonintegral || self.big {
                ColType::Double
            } else {
                ColType::Integer
            }
        } else if self.n_num == values && self.currencies.len() > 1 {
            w.push(format!(
                "{name}: amounts in different currencies ({}); kept as text so they are not added together",
                self.currencies.iter().cloned().collect::<Vec<_>>().join(", ")
            ));
            ColType::Text
        } else if self.n_num == values {
            w.push(format!("{name}: numbers use both '.' and ',' as the decimal separator; kept as text"));
            ColType::Text
        } else if self.n_date == values {
            let mut ok = true;
            if self.n_amb_date > 0 {
                if self.df_evidence > 0 && self.mf_evidence > 0 {
                    w.push(format!(
                        "{name}: dates in both day-first ('{}') and month-first ('{}') order; kept as text",
                        self.df_example.as_deref().unwrap_or(""),
                        self.mf_example.as_deref().unwrap_or("")
                    ));
                    ok = false;
                } else if self.df_evidence > 0 {
                    conv.date_order = DateOrder::DayFirst;
                } else if self.mf_evidence > 0 {
                    conv.date_order = DateOrder::MonthFirst;
                } else {
                    w.push(format!(
                        "{name}: dates ambiguous (no day above 12, e.g. '{}'): assumed {}",
                        self.amb_date_example.as_deref().unwrap_or(""),
                        if opts.ambiguous_date_order == DateOrder::DayFirst { "day-first" } else { "month-first" }
                    ));
                }
                let invalid = if conv.date_order == DateOrder::DayFirst { self.invalid_df } else { self.invalid_mf };
                if ok && invalid > 0 {
                    w.push(format!("{name}: {invalid} values are not valid dates in the column's order; kept as text"));
                    ok = false;
                }
                if ok && self.two_digit_years > 0 {
                    w.push(format!("{name}: two-digit years read as 1970-2069"));
                }
            }
            if !ok {
                ColType::Text
            } else if self.has_time {
                ColType::Timestamp
            } else {
                ColType::Date
            }
        } else if self.n_bool == values {
            if self.yesno {
                w.push(format!("{name}: yes/no values stored as true/false"));
            }
            ColType::Boolean
        } else {
            let typed = self.n_num.max(self.n_date);
            if typed * 10 >= values * 8 {
                let what = if self.n_num >= self.n_date { "numbers" } else { "dates" };
                let ex = self.text_examples.first().cloned().unwrap_or_default();
                w.push(format!(
                    "{name}: mostly {what} ({typed} of {values}), but other values (e.g. '{ex}') keep it as text"
                ));
            }
            ColType::Text
        };
        if ty != ColType::Text && self.markers > 0 {
            w.push(format!(
                "{name}: {} placeholder values ({}) stored as NULL",
                self.markers,
                self.marker_examples.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(", ")
            ));
        }
        if self.errors > 0 {
            w.push(format!(
                "{name}: {} error cells ({}) stored as {}",
                self.errors,
                self.error_examples.join(", "),
                if ty == ColType::Text { "their error text" } else { "NULL" }
            ));
        }
        Decision { ty, conv, unit, warnings: w }
    }
}

/// The decision for one column.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// Stored type.
    pub ty: ColType,
    /// How cells are converted.
    pub conv: Conversion,
    /// Unit found in the values (`$`, `%`).
    pub unit: Option<String>,
    /// Warnings for the table.
    pub warnings: Vec<String>,
}

/// Convert one cell under a column's decision.
pub fn convert(cell: &Cell, ty: ColType, conv: &Conversion) -> Value {
    let text_val = |c: &Cell| -> Value {
        if c.is_empty() {
            Value::Null
        } else {
            Value::Text(c.display())
        }
    };
    match ty {
        ColType::Text => text_val(cell),
        ColType::Integer | ColType::Double => {
            let v = match cell {
                Cell::Number(f) => Some(*f),
                Cell::Text(s) => lex::lex_number(s.trim()).and_then(|n| n.value(conv.comma_decimal)).map(|v| v.value),
                _ => None,
            };
            match (v, ty) {
                (Some(f), ColType::Integer) => Value::BigInt(f as i64),
                (Some(f), _) => Value::Double(f),
                (None, _) => Value::Null,
            }
        }
        ColType::Boolean => match cell {
            Cell::Bool(b) => Value::Boolean(*b),
            Cell::Text(s) => lex::lex_bool(s).map(|(b, _)| Value::Boolean(b)).unwrap_or(Value::Null),
            _ => Value::Null,
        },
        ColType::Date | ColType::Timestamp => {
            let dm = match cell {
                Cell::DateTime { days, micros } => Some((*days, *micros)),
                Cell::Text(s) => lex::lex_date(s.trim()).and_then(|d| {
                    let (y, m, dd) = d.ymd(conv.date_order)?;
                    Some((lex::days_from_civil(y, m, dd), d.time().map(|t| t.micros()).unwrap_or(0)))
                }),
                _ => None,
            };
            match (dm, ty) {
                (Some((d, _)), ColType::Date) => Value::Date32(d),
                (Some((d, us)), _) => Value::Timestamp(TimeUnit::Microsecond, d as i64 * 86_400_000_000 + us),
                (None, _) => Value::Null,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn decide(vals: &[&str]) -> Decision {
        let mut a = ColAcc::default();
        for v in vals {
            a.add(&Cell::Text(v.to_string()));
        }
        a.decide("c", &InferOptions::default())
    }

    #[test]
    fn numbers_and_units() {
        let d = decide(&["$1,728.00", "$362.00", "$6,912.00"]);
        assert_eq!((d.ty, d.unit.as_deref()), (ColType::Double, Some("$")));
        let d = decide(&["29.5%", "8%"]);
        assert_eq!(d.ty, ColType::Double);
        assert!(d.warnings[0].contains("percent"));
        let d = decide(&["1,234", "900", "4,800"]);
        assert_eq!(d.ty, ColType::Integer);
        assert!(d.warnings[0].contains("thousands"), "{:?}", d.warnings);
        assert_eq!(convert(&Cell::Text("4,800".into()), d.ty, &d.conv), Value::BigInt(4800));
        let d = decide(&["1,5", "2,25", "1.234,5"]);
        assert!(d.conv.comma_decimal && d.ty == ColType::Double && d.warnings.is_empty());
        assert_eq!(convert(&Cell::Text("1.234,5".into()), d.ty, &d.conv), Value::Double(1234.5));
        assert_eq!(decide(&["1,5", "1,234.5"]).ty, ColType::Text);
        assert_eq!(decide(&["$5", "€5"]).ty, ColType::Text);
        let d = decide(&["5", "n/a", "7"]);
        assert_eq!(d.ty, ColType::Integer);
        assert!(d.warnings[0].contains("NULL"));
        let d = decide(&["1", "2", "3", "4", "x"]);
        assert_eq!(d.ty, ColType::Text);
        assert!(d.warnings[0].contains("mostly numbers"));
    }

    #[test]
    fn dates_record_their_ambiguity() {
        let d = decide(&["25/05/2031", "03/04/2031"]);
        assert_eq!((d.ty, d.conv.date_order), (ColType::Date, DateOrder::DayFirst));
        assert!(d.warnings.is_empty());
        assert_eq!(
            convert(&Cell::Text("03/04/2031".into()), d.ty, &d.conv),
            Value::Date32(lex::days_from_civil(2031, 4, 3))
        );
        let d = decide(&["05/25/2031", "03/04/2031"]);
        assert_eq!(d.conv.date_order, DateOrder::MonthFirst);
        let d = decide(&["03/04/2031", "01/02/2031"]);
        assert_eq!(d.ty, ColType::Date);
        assert!(d.warnings[0].contains("ambiguous") && d.warnings[0].contains("day-first"));
        let d = decide(&["25/05/2031", "05/25/2031"]);
        assert_eq!(d.ty, ColType::Text);
        assert!(d.warnings[0].contains("both"));
        assert_eq!(decide(&["2031-04-03 10:00", "2031-04-04"]).ty, ColType::Timestamp);
    }

    #[test]
    fn booleans_and_mixed() {
        let d = decide(&["yes", "no", "Yes"]);
        assert_eq!(d.ty, ColType::Boolean);
        assert!(d.warnings[0].contains("yes/no"));
        assert_eq!(decide(&["TRUE", "false"]).warnings.len(), 0);
        assert_eq!(decide(&["North", "South"]).ty, ColType::Text);
        assert_eq!(decide(&["SH-4100", "SH-4101"]).ty, ColType::Text);
    }
}
