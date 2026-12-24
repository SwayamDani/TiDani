//! The classifier's decision table (README, "Rare terms") and a property test
//! that numbers and dates are never identifier-like.
//!
//! Every row is `(text, identifier_like)`. `text` is what the document says;
//! the test runs it through `tokenize_document` (so folding and run-splitting
//! happen first) and checks the first, whole-run token, and, when the row is
//! a bare term, `is_identifier_like` directly.
#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use proptest::prelude::*;
use swarm_tokenizer::*;

/// KEEP: exact identifiers worth routing on.
const KEEP: &[&str] = &[
    // error codes, constants
    "ERR_CONN_RESET",
    "E_ACCESS_DENIED",
    "ECONNREFUSED_1",
    "HTTP_404_NOT_FOUND",
    "SQLITE_BUSY",
    "ORA-00942",
    "ERR-4021",
    "0x7fffe2a1",
    "0xDEADBEEF",
    "0xFF",
    "0x10",
    // ticket and document ids
    "INV-2024-00817",
    "INV-2029-00418",
    "JIRA-1234",
    "PROJ-77",
    "BUG-9",
    "CVE-2024-3094",
    "PO-2024-0031",
    "RMA-558210",
    "ticket-48213-b",
    "ACME-PRD-0042",
    // code identifiers
    "getUserById",
    "HTTPServer",
    "parseJSONResponse",
    "snake_case_name",
    "get_user_by_id",
    "MAX_RETRY_COUNT",
    "kebab-case-name",
    "std::collections::HashMap",
    "pkg.module.func",
    "com.example.app.Main",
    "iPhone",
    "McDonald",
    "XMLHttpRequest",
    "x86_64",
    "utf8mb4",
    "sha256",
    "md5sum",
    "i18n_strings",
    "k8s_cluster",
    "a100",
    "RTX4090",
    "GPT4o",
    "ipv4",
    "ipv6",
    // SKUs, serials, part numbers
    "AB-1203-X",
    "XK-9981",
    "SN-8841-2209-77",
    "SN4821Z",
    "PN-100-200",
    "LM358N",
    "ATmega328P",
    "STM32F407",
    "IRF540N",
    "1203-X",
    "A-100",
    "B12345",
    "WX-2290-BLK",
    "SKU-009913",
    // hashes, uuids, tokens
    "550e8400-e29b-41d4-a716-446655440000",
    "3f2a9c1",
    "9b74c9897bac770ffc029102a200c5de",
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    "a1b2c3d4",
    "xk_live_9Zq2Lm7RtV4wPc8NbY3sKd6F",
    "AKIAIOSFODNN7EXAMPLE",
    "00:1a:2b:3c:4d:5e",
    // versions with letters
    "v2.14.3",
    "v1.0.0",
    "V10.4.2-beta.1",
    "1.2.3-rc1",
    "2.0.0-alpha.2",
    "python3.11",
    "node18",
    "log4j",
    "log4j2",
    // file names
    "report.pdf",
    "archive.tar.gz",
    "Q3_report_final.xlsx",
    "invoice_2024_03.pdf",
    "main.rs",
    "package.json",
    "IMG_2041.jpg",
    "2024-03-15_backup.sql",
    "src/lib/foo.rs",
    "Users\\bob\\notes.txt",
    "/etc/hosts",
    "node_modules",
    "notes_v2",
    // e-mail and URL host like
    "john.doe@example.com",
    "support@acme.io",
    "example.com",
    "api.example.co.uk",
    "docs.rs",
    "foo.bar.baz",
    "github.com/rust-lang/rust",
    "example.com/path/to/page",
    "key:value_pair",
    "very_long_identifier_without_separators_x",
    "Supercalifragilisticexpialidocious",
];

/// DROP: ordinary words, numbers, dates, times, amounts, units, labels.
const DROP: &[&str] = &[
    // words
    "hello",
    "Hello",
    "NASA",
    "well-known",
    "e.g",
    "i.e",
    "U.S",
    "x",
    "C",
    "don't",
    "Straße",
    "naïve",
    "东京",
    // plain numbers
    "0",
    "7",
    "42",
    "100",
    "2024",
    "1999",
    "12345",
    "00418",
    "1234567",
    "9876543210",
    "123456789012",
    "3.14",
    "3.14159",
    "0.5",
    "1234567.89",
    "1.2.3",
    "10.4.2",
    "2.14.3",
    "192.168.1.1",
    "1,234,567",
    "1_000_000",
    "123_456",
    "٣٤٥٦٧٨",
    "１２３４５",
    // ratios, fractions, ranges, page and phone-like
    "16:9",
    "3/4",
    "1/2",
    "24/7",
    "10-20",
    "12-14",
    "555-1234",
    "555-123-4567",
    "1-555-123-4567",
    "020.7946.0958",
    "4111-1111-1111-1111",
    "123-45-6789",
    "90210-1234",
    // dates
    "2024-03-15",
    "2024-3-5",
    "2024/03/15",
    "2024.03.15",
    "20240315",
    "15/03/2024",
    "03/15/2024",
    "15.03.2024",
    "15-03-2024",
    "15/3/24",
    "3/15/24",
    "15-Mar-2024",
    "Mar-15-2024",
    "15Mar2024",
    "March-2024",
    "Mon-15",
    "2024-03",
    "03-15",
    "1999-12-31",
    // times
    "12:30",
    "9:05",
    "10:15:22",
    "23:59:59",
    "12:30:15.123",
    "10:15:22.123456",
    "12:30pm",
    "9:05AM",
    "5pm",
    "11am",
    // date-times
    "2024-03-15T10:15:22Z",
    "2024-03-15T10:15:22",
    "2024-03-15T10:15:22.123456789Z",
    "20240315T101522Z",
    "2024-03-15T10:15Z",
    // periods and labels
    "2024Q3",
    "Q3",
    "q4",
    "Q3-2024",
    "H1",
    "H2",
    "FY2024",
    "FY24",
    "CY2023",
    "W12",
    "2024W12",
    "2024-W12",
    "p12",
    "pp12-14",
    "v2",
    "v3",
    "Qt5",
    "7-K",
    "a4",
    "B2",
    "s3",
    "ec2",
    "h264",
    // amounts, percentages, units, ordinals
    "1st",
    "2nd",
    "3rd",
    "4th",
    "21st",
    "100th",
    "10kg",
    "3.5mm",
    "5km",
    "2.5GB",
    "16GB",
    "512MB",
    "100ms",
    "60fps",
    "3GHz",
    "220V",
    "10lbs",
    "5ft",
    "1920x1080",
    "4x4",
    "1e10",
    "2e5",
    "10min",
    "2hrs",
    "100USD",
    "USD1000",
    "50k",
    "3d",
];

/// Tokens that only exist after the tokeniser has stripped symbols: the row
/// is the text, the first token is the one classified.
const AS_TYPED_DROP: &[&str] = &[
    "$1,234.50",
    "€5",
    "50%",
    "100%",
    "12.5%",
    "+1-555-123-4567",
    "#1234",
    "(555)",
    "$1,000,000",
    "£99.99",
    "1,234.50",
    "10-20%",
    "2024-03-15 10:15:22",
];

fn first_rare(text: &str) -> bool {
    tokenize_document(text).first().unwrap_or_else(|| panic!("no tokens for {text:?}")).rare
}

#[test]
fn keep_table() {
    let mut bad = Vec::new();
    for t in KEEP {
        if !is_identifier_like(t) {
            bad.push(format!("is_identifier_like({t:?}) = false"));
        }
        if !first_rare(t) {
            bad.push(format!("first token of {t:?} not rare"));
        }
    }
    assert!(bad.is_empty(), "must keep:\n{}", bad.join("\n"));
}

#[test]
fn drop_table() {
    let mut bad = Vec::new();
    for t in DROP {
        if is_identifier_like(t) {
            bad.push(format!("is_identifier_like({t:?}) = true"));
        }
        if first_rare(t) {
            bad.push(format!("first token of {t:?} is rare"));
        }
    }
    for t in AS_TYPED_DROP {
        if first_rare(t) {
            bad.push(format!("first token of {t:?} is rare"));
        }
    }
    assert!(bad.is_empty(), "must drop:\n{}", bad.join("\n"));
}

#[test]
fn table_is_big_enough() {
    assert!(KEEP.len() + DROP.len() + AS_TYPED_DROP.len() >= 150);
}

/// Every token of a date, time or number written in a common way is dropped,
/// whatever the digits.
#[test]
fn parts_of_dates_are_not_rare() {
    for text in ["2024-03-15", "15/03/2024", "12:30:15", "2024-03-15T10:15:22Z", "1,234,567"] {
        for t in tokenize_document(text) {
            assert!(!t.rare, "{text:?} produced rare token {:?}", t.term);
        }
    }
}

fn digits(min: usize, max: usize) -> impl Strategy<Value = String> {
    proptest::collection::vec(0u8..10, min..=max).prop_map(|v| v.into_iter().map(|d| char::from(b'0' + d)).collect())
}

fn sep() -> impl Strategy<Value = &'static str> {
    prop_oneof![Just("-"), Just("/"), Just("."), Just(":"), Just("_"), Just(",")]
}

fn numeric_shaped() -> impl Strategy<Value = String> {
    prop_oneof![
        // digits only
        digits(1, 40),
        // digit groups joined by separators: dates, times, versions, phones
        (digits(1, 8), proptest::collection::vec((sep(), digits(1, 8)), 1..6)).prop_map(|(first, rest)| {
            let mut s = first;
            for (sp, d) in rest {
                s.push_str(sp);
                s.push_str(&d);
            }
            s
        }),
        // ISO date-times
        (digits(4, 4), digits(2, 2), digits(2, 2), digits(2, 2), digits(2, 2), digits(2, 2))
            .prop_map(|(y, mo, d, h, mi, s)| format!("{y}-{mo}-{d}T{h}:{mi}:{s}Z")),
        // number + unit / ordinal / meridiem
        (
            digits(1, 6),
            prop_oneof![
                Just("st"),
                Just("nd"),
                Just("th"),
                Just("kg"),
                Just("mm"),
                Just("GB"),
                Just("ms"),
                Just("pm"),
                Just("AM"),
                Just("USD"),
                Just("km"),
                Just("MHz")
            ]
        )
            .prop_map(|(d, u)| format!("{d}{u}")),
        // year + quarter, fiscal year
        (digits(4, 4), 1u8..5).prop_map(|(y, q)| format!("{y}Q{q}")),
        digits(2, 4).prop_map(|y| format!("FY{y}")),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]

    #[test]
    fn numbers_and_dates_are_never_identifier_like(s in numeric_shaped()) {
        prop_assert!(!is_identifier_like(&s), "{s}");
        for t in tokenize_document(&s) {
            prop_assert!(!t.rare, "{} produced rare {}", s, t.term);
        }
    }

    /// A digit-only term (any script's digits) is never identifier-like,
    /// however many separators it has, as long as it holds no `@` or `\`.
    #[test]
    fn digit_only_terms_are_never_identifier_like(
        s in "[0-9]{1,10}([-./:,_][0-9]{1,10}){0,5}"
    ) {
        prop_assert!(!is_identifier_like(&s));
    }
}
