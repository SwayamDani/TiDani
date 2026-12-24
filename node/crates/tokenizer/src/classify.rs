//! "Identifier-like or rare-looking" classifier (README, "Rare terms").

/// Whether a term looks like an identifier, name or code rather than an
/// ordinary word. The router puts only such terms in the Bloom lane.
///
/// Pass the surface form (after NFKC, before case folding) when you have it:
/// the mixed-case signal needs the original capitals. Given an already
/// folded term, every other signal still works.
///
/// The decision has two stages.
///
/// **Veto: numbers and calendar text are never identifier-like** (see
/// [`is_number_or_calendar`]). This runs first because a timestamp such as
/// `2024-03-15T10:15:22.123Z` is long and a date such as `15/03/2024` has a
/// slash, so the signals below would accept both.
///
/// **Signals.** True when any of:
/// - letters and digits both present and at least four characters
///   (`sha256`, `INV-2029-00418`, `v2.14.3`; not `v2`, `h2`, `q3`, `ec2`);
/// - an underscore, `@`, `/` or `\`;
/// - a dot between characters in a term with letters, unless every
///   dot-separated piece is a single character (`report.pdf`,
///   `pkg.module.func`, but not `e.g`);
/// - three or more hyphen-separated pieces (`kebab-case-name`); a two-piece
///   hyphenated word such as `well-known` does not count;
/// - a capital letter anywhere but first, together with a lowercase letter
///   (`getUserById`, `iPhone`, `HTTPServer`); `NASA` and `Hello` do not count;
/// - twenty or more characters (hashes, tokens, very long words).
///
/// Apostrophes are ignored. The empty string is not identifier-like.
/// No allocation; the same code runs natively and in WebAssembly.
pub fn is_identifier_like(term: &str) -> bool {
    if is_number_or_calendar(term) {
        return false;
    }
    let mut letters = 0usize;
    let mut digits = 0usize;
    let mut upper = 0usize;
    let mut lower = 0usize;
    let mut late_upper = false;
    let mut dots = 0usize;
    let mut chars = 0usize;
    let mut seen_letter = false;
    for c in term.chars() {
        if is_apostrophe(c) {
            continue;
        }
        chars += 1;
        match c {
            '_' | '@' | '/' | '\\' => return true,
            '.' => dots += 1,
            _ => {}
        }
        if c.is_numeric() {
            digits += 1;
        } else if c.is_alphabetic() {
            letters += 1;
            if c.is_uppercase() {
                upper += 1;
                if seen_letter {
                    late_upper = true;
                }
            } else if c.is_lowercase() {
                lower += 1;
            }
            seen_letter = true;
        }
    }
    // Short letter+digit labels (`v2`, `h2`, `q3`, `a4`, `ec2`) are ordinary
    // vocabulary; real codes are longer.
    if letters > 0 && digits > 0 && chars >= MIN_MIXED_LEN {
        return true;
    }
    if chars >= 20 {
        return true;
    }
    if upper > 0 && lower > 0 && late_upper {
        return true;
    }
    if dots > 0 && letters > 0 {
        let mut pieces = term.split('.').filter(|p| !p.is_empty());
        let first = pieces.next();
        let mut count = usize::from(first.is_some());
        let mut any_long = first.is_some_and(|p| p.chars().count() > 1);
        for p in pieces {
            count += 1;
            any_long |= p.chars().count() > 1;
        }
        if count > 1 && any_long {
            return true;
        }
    }
    term.split(['-', '\u{2010}']).filter(|p| !p.is_empty()).count() >= 3
}

/// Shortest letters-and-digits term that counts as a code.
const MIN_MIXED_LEN: usize = 4;

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}')
}

// --- numbers and calendar text ---------------------------------------------
//
// Dates, times, amounts, percentages, quantities, ordinals, phone and page
// numbers are frequent in every document and say nothing about which node to
// ask; they would also fill the filter (about 10 bits each) and tell whoever
// holds the routing key which dates and amounts appear (RFC 0002 9.5).
//
// The tokeniser hands the classifier whole runs (`2024-03-15`, `12:30`,
// `15/03/2024`, `10kg`, `2024Q3`), already stripped of symbols such as `$`,
// `%` and `+`, so the rule works on the run: split it into digit groups,
// letter groups and separators, and veto it when it contains digits and
// nothing else but the allowed pieces below. Anything with another letter
// group (`INV`, `AB`, `v`, `fffe`) is not numeric text and is judged by the
// signals instead.

/// Letters that may follow digits directly: ordinals, meridiem, time zones,
/// and common units (`1st`, `5pm`, `10kg`, `3.5mm`, `2.5GB`, `220V`).
const AFTER_DIGITS: &[&str] = &[
    "st", "nd", "rd", "th", "am", "pm", "utc", "gmt", "z", "d", "h", "m", "s", "w", "y", "k", "mo", "yr", "yrs", "hr",
    "hrs", "min", "mins", "sec", "secs", "ms", "ns", "kg", "g", "mg", "lb", "lbs", "oz", "t", "km", "cm", "mm", "nm",
    "ft", "in", "mi", "yd", "l", "ml", "kb", "mb", "gb", "tb", "pb", "kib", "mib", "gib", "tib", "bps", "kbps", "mbps",
    "gbps", "hz", "khz", "mhz", "ghz", "v", "kv", "mv", "kw", "mw", "ma", "kwh", "wh", "px", "pt", "em", "dpi", "fps",
    "rpm", "mph", "kph", "db", "usd", "eur", "gbp", "jpy", "cad", "aud", "chf", "inr", "cny",
];

/// Letters that must be followed directly by digits: quarter, half, week,
/// fiscal year, page, and currency codes (`Q3`, `H1`, `W12`, `FY2024`,
/// `pp12`, `USD1000`).
const BEFORE_DIGITS: &[&str] =
    &["q", "h", "w", "wk", "fy", "cy", "p", "pp", "pg", "usd", "eur", "gbp", "jpy", "cad", "aud", "chf", "inr", "cny"];

/// Letters that must have digits on both sides: ISO date-time `T`,
/// resolutions and sizes `x`, exponents `e` (`15T10`, `1920x1080`, `1e10`).
const BETWEEN_DIGITS: &[&str] = &["t", "x", "e"];

/// Month and weekday names, short and long; allowed anywhere (`15-Mar-2024`,
/// `March-2024`, `Mon-15`).
const CALENDAR_WORDS: &[&str] = &[
    "jan",
    "feb",
    "mar",
    "apr",
    "may",
    "jun",
    "jul",
    "aug",
    "sep",
    "sept",
    "oct",
    "nov",
    "dec",
    "january",
    "february",
    "march",
    "april",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
    "mon",
    "tue",
    "tues",
    "wed",
    "thu",
    "thur",
    "thurs",
    "fri",
    "sat",
    "sun",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

fn in_table(table: &[&str], word: &str) -> bool {
    table.iter().any(|w| w.eq_ignore_ascii_case(word))
}

/// Characters that may separate groups inside a number or date. `@` and `\`
/// are left out on purpose: they mark e-mail addresses and paths.
fn is_numeric_separator(c: char) -> bool {
    matches!(c, '-' | '\u{2010}' | '.' | ',' | ':' | ';' | '/' | '_' | '\u{B7}' | '\'' | '\u{2019}' | ' ')
}

/// True when `term` is a number or calendar text and so never a rare term.
///
/// Accepted: at least one digit (any script), and otherwise only separators
/// (`- . , : ; / _ ·`, apostrophes, space) and ASCII letter groups from the
/// tables above, each in its allowed position:
///
/// - digits alone, with or without separators: `2024`, `00418`, `3.14`,
///   `1.2.3`, `192.168.1.1`, `1,234,567`, `555-123-4567`, `16:9`, `24/7`,
///   `4111-1111-1111-1111`, and every numeric date or time (`2024-03-15`,
///   `15/03/2024`, `12:30:15.123`);
/// - digits with ordinals, meridiem, units: `1st`, `5pm`, `12:30pm`, `10kg`,
///   `3.5mm`, `2.5GB`, `1920x1080`, `1e10`, `100USD`;
/// - periods and pages: `2024Q3`, `Q3-2024`, `H1`, `FY2024`, `2024W12`,
///   `pp12-14`;
/// - ISO date-times: `2024-03-15T10:15:22.123Z`, `20240315T101522Z`;
/// - month and weekday names beside digits: `15-Mar-2024`, `March-2024`.
///
/// A term that starts with `0x` is a hex literal, never a number here.
/// `v2.14.3` is not accepted: the `v` is in no table, so a version with an
/// explicit `v` stays identifier-like while a bare `2.14.3` does not.
fn is_number_or_calendar(term: &str) -> bool {
    if term.len() >= 2 && term.as_bytes()[..2].eq_ignore_ascii_case(b"0x") {
        return false;
    }
    let mut any_digit = false;
    let mut prev_digit = false; // the previous character was a digit
    let mut rest = term;
    while let Some(c) = rest.chars().next() {
        if c.is_numeric() {
            any_digit = true;
            prev_digit = true;
            rest = &rest[c.len_utf8()..];
        } else if c.is_alphabetic() {
            // A group of letters.
            let end = rest.char_indices().find(|&(_, x)| !x.is_alphabetic()).map_or(rest.len(), |(i, _)| i);
            let (word, after) = rest.split_at(end);
            if !word.is_ascii() {
                return false;
            }
            let next_digit = after.chars().next().is_some_and(char::is_numeric);
            let ok = in_table(CALENDAR_WORDS, word)
                || (prev_digit && in_table(AFTER_DIGITS, word))
                || (next_digit && in_table(BEFORE_DIGITS, word))
                || (prev_digit && next_digit && in_table(BETWEEN_DIGITS, word));
            if !ok {
                return false;
            }
            prev_digit = false;
            rest = after;
        } else if is_numeric_separator(c) {
            prev_digit = false;
            rest = &rest[c.len_utf8()..];
        } else {
            return false;
        }
    }
    any_digit
}
