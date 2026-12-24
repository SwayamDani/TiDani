//! Lexing single cell texts: numbers (currency, percent, thousands and
//! decimal separators), dates (ISO, slash-style with day/month order left
//! open, month names), booleans and placeholders for "no value".
//!
//! Nothing here decides a column's type. A lexeme keeps what the text proves
//! and what it leaves open (which separator is the decimal one, whether
//! 03/04 is day-first), so the column decision in `infer` can weigh the
//! evidence of all values together, never one row at a time.

/// Which character a number's text proves to be the decimal separator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SepEvidence {
    /// No separator, or only unambiguous group separators (spaces, apostrophes).
    None,
    /// Proves `.` is the decimal separator (`1,234.5`, `1,234,567`, `12.75`).
    Dot,
    /// Proves `,` is the decimal separator (`1.234,5`, `1.234.567`, `12,75`).
    Comma,
    /// `1,234`: a thousands separator, or a decimal comma; the text cannot tell.
    AmbiguousComma,
    /// `1.234`: a decimal point, or a thousands dot; the text cannot tell.
    AmbiguousDot,
}

/// A number as written: sign, currency, percent, and the digits with separators.
#[derive(Debug, Clone, PartialEq)]
pub struct NumLex {
    neg: bool,
    /// Currency symbol or ISO code, as written (`$`, `€`, `EUR`).
    pub currency: Option<String>,
    /// Written with a trailing `%`.
    pub percent: bool,
    /// Digits and separators only.
    core: String,
    /// Scientific notation (`1.5e3`): no group separators, `.` decimal.
    sci: bool,
    /// What the separators prove.
    pub evidence: SepEvidence,
}

const CURRENCY_SYMBOLS: &[&str] =
    &["$", "€", "£", "¥", "₹", "₩", "₽", "₺", "₪", "₫", "₱", "฿", "₦", "₴", "R$", "US$", "C$", "A$", "kr", "Fr."];
const CURRENCY_CODES: &[&str] = &[
    "USD", "EUR", "GBP", "JPY", "CNY", "INR", "CHF", "CAD", "AUD", "NZD", "SEK", "NOK", "DKK", "PLN", "CZK", "HUF",
    "BRL", "MXN", "ZAR", "KRW", "SGD", "HKD", "TRY", "RUB", "ILS", "AED", "SAR",
];

fn is_group_space(c: char) -> bool {
    matches!(c, ' ' | '\u{a0}' | '\u{202f}' | '\u{2009}' | '\'')
}

fn strip_currency_prefix(s: &str) -> Option<(&'static str, &str)> {
    for code in CURRENCY_CODES {
        if let Some(rest) = s.strip_prefix(code) {
            if rest.starts_with(|c: char| c.is_ascii_digit() || c == ' ' || c == '-' || c == '.') {
                return Some((code, rest.trim_start()));
            }
        }
    }
    // Longest symbols first so `US$` wins over `$`.
    let mut syms: Vec<&&str> = CURRENCY_SYMBOLS.iter().collect();
    syms.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for sym in syms {
        if let Some(rest) = s.strip_prefix(*sym) {
            return Some((sym, rest.trim_start()));
        }
    }
    None
}

fn strip_currency_suffix(s: &str) -> Option<(&'static str, &str)> {
    for code in CURRENCY_CODES {
        if let Some(rest) = s.strip_suffix(code) {
            if rest.ends_with(|c: char| c.is_ascii_digit() || c == ' ' || c == '.') {
                return Some((code, rest.trim_end()));
            }
        }
    }
    let mut syms: Vec<&&str> = CURRENCY_SYMBOLS.iter().collect();
    syms.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for sym in syms {
        if let Some(rest) = s.strip_suffix(*sym) {
            return Some((sym, rest.trim_end()));
        }
    }
    None
}

/// Lex `text` as a number, or `None` when it is not one.
pub fn lex_number(text: &str) -> Option<NumLex> {
    let mut s = text.trim();
    if s.is_empty() || s.len() > 64 {
        return None;
    }
    let mut neg = false;
    let mut currency: Option<String> = None;
    let mut percent = false;
    if s.starts_with('(') && s.ends_with(')') && s.len() > 2 {
        neg = true;
        s = s[1..s.len() - 1].trim();
    }
    // Sign and currency may come in either order at the front.
    for _ in 0..2 {
        if let Some(rest) = s.strip_prefix(['-', '−']) {
            if neg {
                return None;
            }
            neg = true;
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix('+') {
            s = rest.trim_start();
        } else if currency.is_none() {
            if let Some((sym, rest)) = strip_currency_prefix(s) {
                currency = Some(sym.to_string());
                s = rest;
            }
        }
    }
    if let Some(rest) = s.strip_suffix('%') {
        percent = true;
        s = rest.trim_end();
    }
    if let Some(rest) = s.strip_suffix(['-', '−']) {
        if neg {
            return None;
        }
        neg = true;
        s = rest.trim_end();
    }
    if currency.is_none() {
        if let Some((sym, rest)) = strip_currency_suffix(s) {
            currency = Some(sym.to_string());
            s = rest;
        }
    }
    if percent && currency.is_some() {
        return None;
    }
    if s.is_empty() || !s.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    // Scientific notation: plain digits, optional `.`, exponent.
    if let Some(epos) = s.find(['e', 'E']) {
        let (m, e) = (&s[..epos], &s[epos + 1..]);
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        let mant_ok = !m.is_empty()
            && m.chars().all(|c| c.is_ascii_digit() || c == '.')
            && m.matches('.').count() <= 1
            && m.chars().any(|c| c.is_ascii_digit());
        if mant_ok && !e.is_empty() && e.len() <= 3 && e.chars().all(|c| c.is_ascii_digit()) {
            return Some(NumLex { neg, currency, percent, core: s.to_string(), sci: true, evidence: SepEvidence::Dot });
        }
        return None;
    }
    if !s.chars().all(|c| c.is_ascii_digit() || c == ',' || c == '.' || is_group_space(c)) {
        return None;
    }
    if !(s.starts_with(|c: char| c.is_ascii_digit()) || (s.starts_with('.') && s.len() > 1)) {
        return None;
    }
    if !s.ends_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let evidence = separator_evidence(s)?;
    Some(NumLex { neg, currency, percent, core: s.to_string(), sci: false, evidence })
}

/// Group sizes `1-3, 3, 3, ...` for an integer part split on `sep`.
fn groups_ok(int_part: &str, sep: char) -> bool {
    let mut parts = int_part.split(sep);
    let Some(first) = parts.next() else { return false };
    if first.is_empty() || first.len() > 3 || !first.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    parts.all(|p| p.len() == 3 && p.chars().all(|c| c.is_ascii_digit()))
}

fn int_part_ok(int_part: &str, group: Option<char>) -> bool {
    if int_part.is_empty() {
        return true; // ".5"
    }
    // Spaces and apostrophes are always group separators.
    let spaced: String = int_part.chars().map(|c| if is_group_space(c) { '\u{0}' } else { c }).collect();
    let has_space = spaced.contains('\u{0}');
    match (group, has_space) {
        (None, false) => int_part.chars().all(|c| c.is_ascii_digit()),
        (None, true) => groups_ok(&spaced, '\u{0}'),
        (Some(g), false) => groups_ok(int_part, g),
        (Some(_), true) => false,
    }
}

fn separator_evidence(s: &str) -> Option<SepEvidence> {
    let commas = s.matches(',').count();
    let dots = s.matches('.').count();
    let frac_ok = |f: &str| !f.is_empty() && f.chars().all(|c| c.is_ascii_digit());
    match (commas, dots) {
        (0, 0) => int_part_ok(s, None).then_some(SepEvidence::None),
        (c, d) if c > 0 && d > 0 => {
            let last_comma = s.rfind(',')?;
            let last_dot = s.rfind('.')?;
            let (dec, group, ev) =
                if last_dot > last_comma { ('.', ',', SepEvidence::Dot) } else { (',', '.', SepEvidence::Comma) };
            if s.matches(dec).count() != 1 {
                return None;
            }
            let pos = s.rfind(dec)?;
            (int_part_ok(&s[..pos], Some(group)) && frac_ok(&s[pos + 1..])).then_some(ev)
        }
        _ => {
            let c = commas.max(dots);
            let sep = if commas > 0 { ',' } else { '.' };
            if c >= 2 {
                // Several of one separator: it can only be the group separator.
                return int_part_ok(s, Some(sep)).then_some(if sep == ',' {
                    SepEvidence::Dot
                } else {
                    SepEvidence::Comma
                });
            }
            let pos = s.find(sep)?;
            let (int_part, frac) = (&s[..pos], &s[pos + 1..]);
            if !frac_ok(frac) || !int_part_ok(int_part, None) {
                return None;
            }
            let digits_only = int_part.chars().all(|c| c.is_ascii_digit());
            let could_be_group =
                digits_only && frac.len() == 3 && !int_part.is_empty() && int_part.len() <= 3 && int_part != "0";
            Some(match (sep, could_be_group) {
                (',', true) => SepEvidence::AmbiguousComma,
                ('.', true) => SepEvidence::AmbiguousDot,
                (',', false) => SepEvidence::Comma,
                _ => SepEvidence::Dot,
            })
        }
    }
}

/// The value of a number under one decimal convention.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NumValue {
    /// The value, before any percent scaling (`30%` gives 30).
    pub value: f64,
    /// No fractional digits were written.
    pub integral: bool,
}

impl NumLex {
    /// The value when `,` (if `comma_decimal`) or `.` is the decimal separator.
    pub fn value(&self, comma_decimal: bool) -> Option<NumValue> {
        let (dec, group) = if comma_decimal && !self.sci { (',', '.') } else { ('.', ',') };
        let mut buf = String::with_capacity(self.core.len() + 1);
        let mut integral = true;
        for c in self.core.chars() {
            if c == group || is_group_space(c) {
                continue;
            }
            if c == dec {
                buf.push('.');
                integral = false;
            } else {
                if self.sci && (c == 'e' || c == 'E') {
                    integral = false;
                }
                buf.push(c);
            }
        }
        if buf.starts_with('.') {
            buf.insert(0, '0');
        }
        let v: f64 = buf.parse().ok()?;
        if !v.is_finite() {
            return None;
        }
        Some(NumValue { value: if self.neg { -v } else { v }, integral })
    }
}

/// Words that mean "no value" in a typed column.
pub fn is_null_marker(text: &str) -> bool {
    let t = text.trim();
    matches!(t, "-" | "–" | "—" | "--" | "?" | "." | "#N/A" | "#NA")
        || ["n/a", "na", "null", "none", "nil", "nan", "missing"].iter().any(|w| t.eq_ignore_ascii_case(w))
}

/// A boolean word, and whether it was a yes/no spelling (not true/false).
pub fn lex_bool(text: &str) -> Option<(bool, bool)> {
    let t = text.trim();
    for (w, v, yesno) in [
        ("true", true, false),
        ("false", false, false),
        ("yes", true, true),
        ("no", false, true),
        ("y", true, true),
        ("n", false, true),
    ] {
        if t.eq_ignore_ascii_case(w) {
            return Some((v, yesno));
        }
    }
    None
}

/// A time of day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeOfDay {
    /// Hours, 0-23.
    pub h: u32,
    /// Minutes.
    pub mi: u32,
    /// Seconds.
    pub s: u32,
    /// Microseconds.
    pub us: u32,
}

impl TimeOfDay {
    /// Microseconds since midnight.
    pub fn micros(&self) -> i64 {
        ((self.h as i64 * 60 + self.mi as i64) * 60 + self.s as i64) * 1_000_000 + self.us as i64
    }
}

/// A date as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateLex {
    /// Year, month and day are certain (ISO, year first, or a month name).
    Ymd {
        /// Year.
        y: i32,
        /// Month, 1-12.
        m: u32,
        /// Day of month.
        d: u32,
        /// Time of day, if written.
        time: Option<TimeOfDay>,
    },
    /// `a/b/y`: day-first or month-first; the text alone cannot always tell.
    Ambiguous {
        /// First number.
        a: u32,
        /// Second number.
        b: u32,
        /// Year (two-digit years already widened).
        y: i32,
        /// The year was written with two digits.
        two_digit_year: bool,
        /// Time of day, if written.
        time: Option<TimeOfDay>,
    },
}

/// Order assumed for `a/b/y` dates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DateOrder {
    /// `03/04/2031` is 3 April.
    DayFirst,
    /// `03/04/2031` is 4 March.
    MonthFirst,
}

/// Is `y-m-d` a real calendar date?
pub fn valid_ymd(y: i32, m: u32, d: u32) -> bool {
    if !(1..=12).contains(&m) || d == 0 || !(1..=9999).contains(&y) {
        return false;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    d <= dim[(m - 1) as usize]
}

/// Days since 1970-01-01 (proleptic Gregorian).
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i32 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i32;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i32 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `(y, m, d)` from days since 1970-01-01.
pub fn civil_from_days(z: i32) -> (i32, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

fn month_from_name(w: &str) -> Option<u32> {
    let w = w.trim_end_matches('.').to_ascii_lowercase();
    if w.len() < 3 {
        return None;
    }
    let full = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    for (i, m) in MONTHS.iter().enumerate() {
        if w == *m || full[i] == w || (w == "sept" && i == 8) {
            return Some(i as u32 + 1);
        }
    }
    None
}

fn parse_time(t: &str) -> Option<TimeOfDay> {
    let t = t.trim();
    let t = t.strip_suffix('Z').unwrap_or(t);
    let (t, pm) = if let Some(x) = t.strip_suffix("PM").or_else(|| t.strip_suffix("pm")) {
        (x.trim_end(), Some(true))
    } else if let Some(x) = t.strip_suffix("AM").or_else(|| t.strip_suffix("am")) {
        (x.trim_end(), Some(false))
    } else {
        (t, None)
    };
    let mut parts = t.split(':');
    let h: u32 = num_field(parts.next()?, 1, 2)?;
    let mi: u32 = num_field(parts.next()?, 2, 2)?;
    let (s, us) = match parts.next() {
        None => (0, 0),
        Some(sec) => {
            let (whole, frac) = sec.split_once('.').unwrap_or((sec, ""));
            let s: u32 = num_field(whole, 2, 2)?;
            let us = if frac.is_empty() {
                0
            } else {
                if frac.len() > 9 || !frac.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                let mut f = frac.to_string();
                f.truncate(6);
                while f.len() < 6 {
                    f.push('0');
                }
                f.parse().ok()?
            };
            (s, us)
        }
    };
    if parts.next().is_some() {
        return None;
    }
    let h = match pm {
        None => h,
        Some(_) if h == 0 || h > 12 => return None,
        Some(true) => {
            if h == 12 {
                12
            } else {
                h + 12
            }
        }
        Some(false) => {
            if h == 12 {
                0
            } else {
                h
            }
        }
    };
    (h < 24 && mi < 60 && s < 61).then_some(TimeOfDay { h, mi, s: s.min(59), us })
}

fn num_field(s: &str, min: usize, max: usize) -> Option<u32> {
    (s.len() >= min && s.len() <= max && s.chars().all(|c| c.is_ascii_digit())).then(|| s.parse().ok()).flatten()
}

/// Lex `text` as a date or date-time.
pub fn lex_date(text: &str) -> Option<DateLex> {
    let s = text.trim();
    if s.len() < 6 || s.len() > 40 {
        return None;
    }
    // Split a time part off: ISO `T`, or the first space after a numeric date.
    let (date_part, time) = split_time(s)?;
    let dp = date_part.trim().trim_end_matches(',');
    if let Some(l) = lex_numeric_date(dp, time) {
        return Some(l);
    }
    lex_named_date(dp, time)
}

fn split_time(s: &str) -> Option<(&str, Option<TimeOfDay>)> {
    if let Some(pos) = s.find('T') {
        if pos >= 8 && s[..pos].chars().all(|c| c.is_ascii_digit() || c == '-') {
            return Some((&s[..pos], Some(parse_time(&s[pos + 1..])?)));
        }
    }
    if let Some(pos) = s.find(':') {
        // The time starts at the space before the first colon.
        let sp = s[..pos].rfind(' ')?;
        return Some((&s[..sp], Some(parse_time(&s[sp + 1..])?)));
    }
    Some((s, None))
}

fn lex_numeric_date(s: &str, time: Option<TimeOfDay>) -> Option<DateLex> {
    let sep = s.chars().find(|c| matches!(c, '-' | '/' | '.'))?;
    let parts: Vec<&str> = s.split(sep).collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    if parts[0].len() == 4 {
        let (y, m, d) = (parts[0].parse().ok()?, num_field(parts[1], 1, 2)?, num_field(parts[2], 1, 2)?);
        return valid_ymd(y, m, d).then_some(DateLex::Ymd { y, m, d, time });
    }
    let a = num_field(parts[0], 1, 2)?;
    let b = num_field(parts[1], 1, 2)?;
    let (y, two_digit_year) = match parts[2].len() {
        4 => (parts[2].parse().ok()?, false),
        2 => {
            let yy: i32 = parts[2].parse().ok()?;
            (if yy < 70 { 2000 + yy } else { 1900 + yy }, true)
        }
        _ => return None,
    };
    // `1.5.20` style with a dot and two-digit year reads too much like a version number.
    if sep == '.' && two_digit_year {
        return None;
    }
    if !valid_ymd(y, b, a) && !valid_ymd(y, a, b) {
        return None;
    }
    Some(DateLex::Ambiguous { a, b, y, two_digit_year, time })
}

fn lex_named_date(s: &str, time: Option<TimeOfDay>) -> Option<DateLex> {
    let words: Vec<&str> = s.split([' ', '-', ',', '/']).filter(|w| !w.is_empty()).collect();
    if words.len() != 3 {
        return None;
    }
    let day = |w: &str| -> Option<u32> {
        let w = w.trim_end_matches("st").trim_end_matches("nd").trim_end_matches("rd").trim_end_matches("th");
        num_field(w, 1, 2)
    };
    let year = |w: &str| -> Option<i32> { (w.len() == 4).then(|| w.parse().ok()).flatten() };
    // 3 Apr 2031 | Apr 3 2031 | 2031 Apr 3
    let (y, m, d) = if let (Some(d), Some(m), Some(y)) = (day(words[0]), month_from_name(words[1]), year(words[2])) {
        (y, m, d)
    } else if let (Some(m), Some(d), Some(y)) = (month_from_name(words[0]), day(words[1]), year(words[2])) {
        (y, m, d)
    } else if let (Some(y), Some(m), Some(d)) = (year(words[0]), month_from_name(words[1]), day(words[2])) {
        (y, m, d)
    } else {
        return None;
    };
    valid_ymd(y, m, d).then_some(DateLex::Ymd { y, m, d, time })
}

impl DateLex {
    /// Year, month, day under `order` (ignored for certain dates), if valid.
    pub fn ymd(&self, order: DateOrder) -> Option<(i32, u32, u32)> {
        match *self {
            DateLex::Ymd { y, m, d, .. } => Some((y, m, d)),
            DateLex::Ambiguous { a, b, y, .. } => {
                let (d, m) = if order == DateOrder::DayFirst { (a, b) } else { (b, a) };
                valid_ymd(y, m, d).then_some((y, m, d))
            }
        }
    }

    /// The time part, if written.
    pub fn time(&self) -> Option<TimeOfDay> {
        match *self {
            DateLex::Ymd { time, .. } | DateLex::Ambiguous { time, .. } => time,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn v(s: &str, comma: bool) -> Option<f64> {
        lex_number(s).and_then(|l| l.value(comma)).map(|n| n.value)
    }

    #[test]
    fn numbers() {
        assert_eq!(v("1,234", false), Some(1234.0));
        assert_eq!(v("1,234", true), Some(1.234));
        assert_eq!(v("$1,728.00", false), Some(1728.0));
        assert_eq!(v("1.234.567,89", true), Some(1234567.89));
        assert_eq!(v("1 234,5", true), Some(1234.5));
        assert_eq!(v("(1,200)", false), Some(-1200.0));
        assert_eq!(v("-€12.50", false), Some(-12.5));
        assert_eq!(v("12.5 EUR", false), Some(12.5));
        assert_eq!(v("29.5%", false), Some(29.5));
        assert_eq!(v("1.5e3", false), Some(1500.0));
        assert_eq!(v(".5", false), Some(0.5));
        for bad in
            ["", "abc", "1,23,4", "12-34", "1.2.3", "$", "%", "1,234.5.6", "2031-04-03", "03/04/2031", "SH-4100", "1e"]
        {
            assert!(lex_number(bad).is_none(), "{bad}");
        }
        assert_eq!(lex_number("1,234").unwrap().evidence, SepEvidence::AmbiguousComma);
        assert_eq!(lex_number("1,234,567").unwrap().evidence, SepEvidence::Dot);
        assert_eq!(lex_number("1.234.567").unwrap().evidence, SepEvidence::Comma);
        assert_eq!(lex_number("12,5").unwrap().evidence, SepEvidence::Comma);
        assert_eq!(lex_number("0,500").unwrap().evidence, SepEvidence::Comma);
        assert_eq!(lex_number("1.234").unwrap().evidence, SepEvidence::AmbiguousDot);
        assert!(lex_number("1,234").unwrap().value(false).unwrap().integral);
        assert!(!lex_number("1.5").unwrap().value(false).unwrap().integral);
    }

    #[test]
    fn dates() {
        assert_eq!(lex_date("2031-04-03"), Some(DateLex::Ymd { y: 2031, m: 4, d: 3, time: None }));
        let l = lex_date("03/04/2031").unwrap();
        assert_eq!(l.ymd(DateOrder::DayFirst), Some((2031, 4, 3)));
        assert_eq!(l.ymd(DateOrder::MonthFirst), Some((2031, 3, 4)));
        assert_eq!(lex_date("25/05/2031").unwrap().ymd(DateOrder::MonthFirst), None);
        assert_eq!(lex_date("3 Apr 2031").unwrap().ymd(DateOrder::MonthFirst), Some((2031, 4, 3)));
        assert_eq!(lex_date("April 3, 2031").unwrap().ymd(DateOrder::DayFirst), Some((2031, 4, 3)));
        assert_eq!(lex_date("03-Apr-2031").unwrap().ymd(DateOrder::DayFirst), Some((2031, 4, 3)));
        let t = lex_date("2031-04-03T14:30:05").unwrap();
        assert_eq!(t.time(), Some(TimeOfDay { h: 14, mi: 30, s: 5, us: 0 }));
        assert_eq!(lex_date("2031-04-03 2:30 PM").unwrap().time().unwrap().h, 14);
        for bad in ["2031-02-30", "13/13/2031", "hello", "1.2.3", "2031", "Q1 2031", "SH-4100-1"] {
            assert!(lex_date(bad).is_none(), "{bad}");
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
        assert_eq!(civil_from_days(days_from_civil(2031, 12, 9)), (2031, 12, 9));
    }

    #[test]
    fn bools_and_nulls() {
        assert_eq!(lex_bool("Yes"), Some((true, true)));
        assert_eq!(lex_bool("FALSE"), Some((false, false)));
        assert!(lex_bool("maybe").is_none());
        assert!(is_null_marker("N/A") && is_null_marker("-") && !is_null_marker("0"));
    }
}
