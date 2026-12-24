//! Every format's structure survives conversion: fixtures built by
//! `tests/fixtures/make_fixtures.py` (python-docx, python-pptx, openpyxl,
//! reportlab, pypdf, msoffcrypto-tool, LibreOffice) and small inputs built
//! here. Each fact is a distinctive `FACT-...` token.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use convert::document::{Element, ElementKind, Unit};
use convert::outcome::Confidence;
use convert::registry::{ConverterId, FormatId};
use convert::{convert_bytes, Collected, FailureKind, Options, Outcome, SkipReason};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    if name == "rich.ppt" {
        let gz = std::fs::read(fixture("rich.ppt.gz")).unwrap();
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut out).unwrap();
        return out;
    }
    std::fs::read(fixture(name)).unwrap()
}

/// Checks the stream contract: spans in order, inside the text, on char
/// boundaries, non-empty unless a marker; parts inside their element.
pub fn check_stream(c: &Collected) {
    let mut last = 0;
    for e in &c.elements {
        assert!(e.span.start <= e.span.end && e.span.end <= c.text.len(), "{e:?}");
        assert!(e.span.start >= last, "out of order: {e:?}");
        assert!(c.text.is_char_boundary(e.span.start) && c.text.is_char_boundary(e.span.end));
        if !e.kind.is_marker() {
            assert!(!c.span_text(e).trim().is_empty(), "empty element {e:?}");
        }
        for p in e.parts.iter().flatten() {
            assert!(p.start >= e.span.start && p.end <= e.span.end, "part outside {e:?}");
        }
        if let ElementKind::Heading { title, .. } = &e.kind {
            assert!(title.start >= e.span.start && title.end <= e.span.end);
        }
        last = e.span.start;
    }
}

fn run_bytes(name: &str, bytes: &[u8]) -> (Outcome, Collected) {
    let mut c = Collected::default();
    let o = convert_bytes(Path::new(name), bytes, &Options::default(), &mut c);
    check_stream(&c);
    (o, c)
}

fn run(name: &str) -> (Outcome, Collected) {
    run_bytes(name, &fixture_bytes(name))
}

fn converted(o: &Outcome) -> (FormatId, ConverterId) {
    match o {
        Outcome::Converted { format, converter, .. } => (*format, *converter),
        other => panic!("not converted: {other:?}"),
    }
}

/// The single element of `kind` whose text contains `needle`.
fn find<'a>(c: &'a Collected, kind: &'a str, needle: &str) -> &'a Element {
    let hits: Vec<&Element> = c.of_kind(kind).filter(|e| c.span_text(e).contains(needle)).collect();
    assert_eq!(hits.len(), 1, "{kind} containing {needle}: {hits:?}\n{}", c.text);
    hits[0]
}

fn count(c: &Collected, needle: &str) -> usize {
    c.text.matches(needle).count()
}

#[test]
fn docx_structure() {
    let (o, c) = run("rich.docx");
    assert_eq!(converted(&o).0, FormatId::Docx);
    assert!(matches!(find(&c, "heading", "FACT-TITLE").kind, ElementKind::Heading { level: 1, .. }));
    assert!(matches!(find(&c, "heading", "FACT-H2").kind, ElementKind::Heading { level: 2, .. }));
    assert_eq!(find(&c, "list", "FACT-LIST-A").parts.as_ref().map(Vec::len), Some(2));
    let t = find(&c, "table", "FACT-ROW1");
    assert_eq!(t.parts.as_ref().map(Vec::len), Some(3));
    assert!(c.span_text(t).contains("FACT-ROW1 Ostrava Couriers | 12,400 EUR"));
    // The nested table is inside its cell, once.
    assert_eq!(count(&c, "FACT-NESTED-1"), 1);
    assert!(c.span_text(t).contains("FACT-NESTED-1"));
    assert_eq!(find(&c, "header", "FACT-HEADER").label.as_deref(), Some("default"));
    assert_eq!(find(&c, "header", "FACT-FIRST-HEADER").label.as_deref(), Some("first"));
    find(&c, "footer", "FACT-FOOTER");
    find(&c, "footnote", "FACT-FOOTNOTE text");
    assert_eq!(find(&c, "comment", "FACT-COMMENT").label.as_deref(), Some("Reviewer One"));
    find(&c, "paragraph", "FACT-SDT");
    find(&c, "paragraph", "FACT-INSERTED");
    assert_eq!(count(&c, "FACT-TEXTBOX"), 1, "text box once, not its VML fallback");
    assert_eq!(count(&c, "DELETED-TEXT"), 0);
}

#[test]
fn legacy_doc_odt_and_rtf_carry_the_same_facts() {
    for name in ["rich.doc", "rich.odt", "rich.rtf"] {
        let (o, c) = run(name);
        converted(&o);
        for fact in [
            "FACT-TITLE",
            "FACT-BODY",
            "FACT-LIST-A",
            "FACT-ROW1",
            "FACT-NESTED-1",
            "FACT-SDT",
            "FACT-INSERTED",
            "FACT-TEXTBOX",
        ] {
            // LibreOffice's RTF export drops the text box itself.
            if name == "rich.rtf" && fact == "FACT-TEXTBOX" {
                continue;
            }
            assert_eq!(count(&c, fact), 1, "{name}: {fact}\n{}", c.text);
        }
        assert_eq!(count(&c, "DELETED-TEXT"), 0, "{name}");
        find(&c, "header", "FACT-HEADER");
        find(&c, "header", "FACT-FIRST-HEADER");
        find(&c, "footer", "FACT-FOOTER");
        find(&c, "footnote", "FACT-FOOTNOTE text");
        find(&c, "comment", "FACT-COMMENT");
        assert!(c.span_text(find(&c, "table", "FACT-ROW1")).contains("12,400 EUR"), "{name}");
    }
    // Only the OpenDocument file has heading levels (doc styles are not read).
    let (_, c) = run("rich.odt");
    assert!(matches!(find(&c, "heading", "FACT-H2").kind, ElementKind::Heading { level: 2, .. }));
}

fn slide_of(e: &Element) -> u32 {
    match e.unit {
        Some(Unit::Slide(n)) => n,
        ref u => panic!("no slide unit: {u:?}"),
    }
}

#[test]
fn presentations_keep_slides_notes_tables_groups_and_charts() {
    for name in ["rich.pptx", "rich.odp", "rich.ppt"] {
        let (o, c) = run(name);
        converted(&o);
        assert_eq!(c.of_kind("slide").count(), 4, "{name}");
        assert_eq!(slide_of(find(&c, "heading", "FACT-SLIDE1-TITLE")), 1);
        assert_eq!(slide_of(find(&c, "paragraph", "FACT-SLIDE1-BODY")), 1);
        assert_eq!(slide_of(find(&c, "speaker_notes", "FACT-NOTES1")), 1, "{name}");
        assert_eq!(
            c.span_text(find(&c, "speaker_notes", "FACT-NOTES1")),
            "FACT-NOTES1 the Brorkluck cohort has 887 participants"
        );
        assert_eq!(slide_of(find(&c, "speaker_notes", "FACT-NOTES2")), 2);
        assert_eq!(count(&c, "FACT-TROW"), 1);
        assert_eq!(slide_of(find(&c, "paragraph", "FACT-GROUP-A")), 3);
        assert_eq!(slide_of(find(&c, "paragraph", "FACT-GROUP-B")), 3);
        assert_eq!(slide_of(find(&c, "heading", "FACT-SLIDE4-TITLE")), 4);
    }
    let (_, c) = run("rich.pptx");
    assert_eq!(slide_of(find(&c, "table", "FACT-TROW")), 2);
    let chart = find(&c, "paragraph", "FACT-CHART-TITLE");
    assert_eq!(chart.label.as_deref(), Some("chart"));
    assert!(c.span_text(chart).contains("Series: FACT-SERIES Revenue"));
    assert!(c.span_text(chart).contains("FACT-CAT-North"));
    let (_, c) = run("rich.odp");
    find(&c, "table", "FACT-TROW");
}

#[test]
fn spreadsheets_are_sheet_streams() {
    for name in ["book.xlsx", "book.xls", "book.ods"] {
        let (o, c) = run(name);
        converted(&o);
        let sheets: Vec<_> = c.of_kind("sheet").map(|e| e.unit.clone()).collect();
        assert_eq!(sheets, vec![Some(Unit::Sheet("Budget".into())), Some(Unit::Sheet("Notes".into()))], "{name}");
        let t = find(&c, "table", "FACT-CELL");
        assert_eq!(t.unit, Some(Unit::Sheet("Budget".into())));
        assert!(c.span_text(t).contains("FACT-CELL Halvorsen | 1200"), "{name}: {}", c.text);
        assert_eq!(find(&c, "table", "FACT-SHEET2").unit, Some(Unit::Sheet("Notes".into())));
    }
}

fn page_of(e: &Element) -> u32 {
    match e.unit {
        Some(Unit::Page(n)) => n,
        ref u => panic!("no page unit: {u:?}"),
    }
}

#[test]
fn pdf_pages_columns_and_running_lines() {
    let (o, c) = run("columns.pdf");
    let Outcome::Converted { conversion, .. } = &o else { panic!("{o:?}") };
    assert_eq!(conversion.pages, Some(3));
    // The header is identical on every page and kept once. The footer
    // differs by a page number: kept once plus each later page's own wording.
    assert_eq!(count(&c, "FACT-RUNNING-HEADER"), 1);
    assert_eq!(count(&c, "FACT-RUNNING-FOOTER"), 3);
    for p in 2..=3u32 {
        assert_eq!(page_of(find(&c, "footer", &format!("CE-868 - page {p}"))), p);
    }
    find(&c, "header", "FACT-RUNNING-HEADER");
    find(&c, "footer", "FACT-RUNNING-FOOTER Edition CE-868 - page 1");
    for p in 1..=3u32 {
        let h = find(&c, "heading", &format!("FACT-PDF-HEADING Page {p}"));
        assert_eq!(page_of(h), p);
        // Column by column: all of the left column before any of the right.
        let left = c.text.find(&format!("LEFT{p}-11")).unwrap();
        let right = c.text.find(&format!("RIGHT{p}-00")).unwrap();
        assert!(left < right, "page {p}: left column must end before the right one starts");
        assert_eq!(page_of(find(&c, "paragraph", &format!("RIGHT{p}-05"))), p);
    }
    assert_eq!(c.of_kind("page_break").count(), 3);
}

#[test]
fn pdf_form_field_values() {
    let (o, c) = run("form_filled.pdf");
    assert!(matches!(o, Outcome::Converted { .. }), "{o:?}");
    // Filled fields: labelled by tooltip when there is one, by name otherwise; empty fields left out.
    let t = find(&c, "table", "FACT-FORM-ALICE Rivera");
    assert!(c.span_text(t).contains("Applicant full name"), "{}", c.span_text(t));
    assert!(c.span_text(t).contains("FACT-FORM-LISBON"));
    assert!(c.span_text(t).contains("Subscribe to newsletter"));
    assert!(!c.span_text(t).contains("Notes"));
    assert_eq!(count(&c, "FACT-FORM-TITLE"), 1);
}

#[test]
fn pdf_scans_and_encryption() {
    let (o, _) = run("scan_only.pdf");
    assert!(matches!(o, Outcome::Skipped { reason: SkipReason::NoTextLayer, .. }), "{o:?}");
    let (o, c) = run("mixed_scan.pdf");
    let Outcome::Converted { conversion, .. } = &o else { panic!("{o:?}") };
    assert_eq!(conversion.pages_without_text, vec![2]);
    assert_eq!(page_of(find(&c, "paragraph", "FACT-TEXT-PAGE")), 1);
    let (o, _) = run("encrypted_user.pdf");
    assert!(matches!(o, Outcome::Skipped { reason: SkipReason::Encrypted, .. }), "{o:?}");
    // An owner password alone does not stop reading.
    let (o, c) = run("encrypted_owner_only.pdf");
    converted(&o);
    find(&c, "paragraph", "FACT-TEXT-PAGE");
}

#[test]
fn encrypted_office_files_are_detected() {
    let (o, _) = run("encrypted.docx");
    assert!(matches!(o, Outcome::Skipped { reason: SkipReason::Encrypted, format: Some(FormatId::Docx), .. }), "{o:?}");
    // OpenDocument encryption is declared in the manifest.
    let odt = zip_of(&[
        ("mimetype", "application/vnd.oasis.opendocument.text"),
        (
            "META-INF/manifest.xml",
            r#"<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"><manifest:encryption-data manifest:checksum-type="SHA1"/></manifest:file-entry></manifest:manifest>"#,
        ),
        ("content.xml", "\u{1}\u{2}binary"),
    ]);
    let (o, _) = run_bytes("secret.odt", &odt);
    assert!(matches!(o, Outcome::Skipped { reason: SkipReason::Encrypted, .. }), "{o:?}");
}

#[test]
fn mail_messages_and_mailboxes() {
    let (o, c) = run("message.eml");
    converted(&o);
    find(&c, "heading", "FACT-SUBJECT Kühlhalle Großröhrsdorf");
    find(&c, "paragraph", "FACT-MAIL-BODY Die Kühlhalle hielt nur 9 °C.");
    assert!(c.span_text(find(&c, "paragraph", "From: Jörg Weißhäupl")).contains("Date: 2031-03-04"));
    assert_eq!(count(&c, "FACT-HTML-ALT"), 0, "the HTML alternative of a text body is not repeated");
    find(&c, "heading", "FACT-INNER-SUBJECT");
    find(&c, "paragraph", "FACT-INNER-BODY");
    find(&c, "paragraph", "Attachments: FACT-ATTACHMENT.pdf");
    let (o, c) = run("box.mbox");
    assert_eq!(converted(&o).0, FormatId::Mbox);
    find(&c, "heading", "FACT-MBOX-1");
    find(&c, "heading", "FACT-MBOX-2");
    find(&c, "paragraph", "FACT-MBOX-2-BODY");
}

fn zip_of(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut buf);
        for (n, data) in entries {
            let opt = if *n == "mimetype" {
                zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)
            } else {
                zip::write::SimpleFileOptions::default()
            };
            z.start_file(*n, opt).unwrap();
            z.write_all(data.as_bytes()).unwrap();
        }
        z.finish().unwrap();
    }
    buf.into_inner()
}

fn epub(encryption: Option<&str>) -> Vec<u8> {
    let container = r#"<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
    let opf = r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0"><manifest>
<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
<item id="c1" href="Text/chapter%201.xhtml" media-type="application/xhtml+xml"/>
<item id="c2" href="Text/c2.xhtml" media-type="application/xhtml+xml"/></manifest>
<spine><itemref idref="nav"/><itemref idref="c2"/><itemref idref="c1"/></spine></package>"#;
    let mut entries = vec![
        ("mimetype", "application/epub+zip".to_string()),
        ("META-INF/container.xml", container.to_string()),
        ("OEBPS/content.opf", opf.to_string()),
        (
            "OEBPS/nav.xhtml",
            "<html><body><nav><ol><li>FACT-NAV-ENTRY</li></ol></nav><p>FACT-NAV-PAGE</p></body></html>".to_string(),
        ),
        ("OEBPS/Text/chapter 1.xhtml", "<html><body><h1>FACT-CH1</h1><p>FACT-CH1-TEXT</p></body></html>".to_string()),
        ("OEBPS/Text/c2.xhtml", "<html><body><h1>FACT-CH2</h1><p>FACT-CH2-TEXT</p></body></html>".to_string()),
    ];
    if let Some(e) = encryption {
        entries.push(("META-INF/encryption.xml", e.to_string()));
    }
    let refs: Vec<(&str, &str)> = entries.iter().map(|(a, b)| (*a, b.as_str())).collect();
    zip_of(&refs)
}

#[test]
fn epub_follows_the_spine_and_refuses_drm() {
    let (o, c) = run_bytes("book.epub", &epub(None));
    converted(&o);
    assert!(c.text.find("FACT-CH2").unwrap() < c.text.find("FACT-CH1").unwrap(), "spine order");
    assert_eq!(count(&c, "FACT-NAV"), 0, "navigation document skipped");
    find(&c, "paragraph", "FACT-CH1-TEXT");
    let fonts = r#"<encryption><EncryptedData><EncryptionMethod Algorithm="http://www.idpf.org/2008/embedding"/><CipherData><CipherReference URI="OEBPS/font.otf"/></CipherData></EncryptedData></encryption>"#;
    let (o, _) = run_bytes("book.epub", &epub(Some(fonts)));
    converted(&o);
    let drm = r#"<encryption><EncryptedData><EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/><CipherData><CipherReference URI="OEBPS/Text/c2.xhtml"/></CipherData></EncryptedData></encryption>"#;
    let (o, _) = run_bytes("book.epub", &epub(Some(drm)));
    assert!(matches!(o, Outcome::Skipped { reason: SkipReason::Encrypted, .. }), "{o:?}");
}

#[test]
fn html_main_content_only() {
    let html = r#"<!DOCTYPE html><html><head><title>T</title><style>.x{color:red}</style>
<script>var FACT_SCRIPT = 1;</script></head><body><nav>FACT-NAV Home | About</nav>
<header>FACT-PAGE-HEADER</header><main><h1>FACT-MAIN-TITLE</h1><p>FACT-MAIN-P <b>bold</b> text</p>
<ul><li>FACT-LI-1</li><li>FACT-LI-2</li></ul><table><tr><th>Station</th><th>Founded</th></tr><tr><td>FACT-TD</td><td>2004</td></tr></table>
<pre>FACT-PRE  code</pre><div hidden>FACT-HIDDEN</div><aside>FACT-ASIDE</aside></main><footer>FACT-FOOTER-CHROME</footer></body></html>"#;
    let (o, c) = run_bytes("page.html", html.as_bytes());
    converted(&o);
    for gone in
        ["FACT_SCRIPT", "color:red", "FACT-NAV", "FACT-PAGE-HEADER", "FACT-HIDDEN", "FACT-ASIDE", "FACT-FOOTER-CHROME"]
    {
        assert_eq!(count(&c, gone), 0, "{gone} in {}", c.text);
    }
    find(&c, "heading", "FACT-MAIN-TITLE");
    find(&c, "paragraph", "FACT-MAIN-P bold text");
    assert_eq!(find(&c, "list", "FACT-LI-1").parts.as_ref().map(Vec::len), Some(2));
    let t = find(&c, "table", "FACT-TD");
    assert!(matches!(t.kind, ElementKind::Table { header: Some(_) }));
    find(&c, "code_block", "FACT-PRE  code");
    // Without <main>, page chrome is dropped from <body>.
    let (_, c) = run_bytes(
        "p.htm",
        b"<html><body><header>FACT-H</header><p>FACT-BODY-P</p><footer>FACT-F</footer></body></html>",
    );
    assert_eq!((count(&c, "FACT-H"), count(&c, "FACT-F"), count(&c, "FACT-BODY-P")), (0, 0, 1));
    // A declared legacy charset.
    let mut bytes = b"<html><head><meta charset=\"windows-1252\"></head><body><p>Gr".to_vec();
    bytes.extend_from_slice(&[0xFC, 0xDF, 0x65]);
    bytes.extend_from_slice(b"</p></body></html>");
    let (_, c) = run_bytes("legacy.html", &bytes);
    find(&c, "paragraph", "Grüße");
}

#[test]
fn markdown_spans_are_file_offsets() {
    let md = "# FACT-MD Title\n\nPara one.\n\n| a | b |\n|---|---|\n| FACT-MD-ROW | 2 |\n";
    let (o, c) = run_bytes("x.md", md.as_bytes());
    let Outcome::Converted { conversion, .. } = &o else { panic!() };
    assert!(conversion.text_is_source);
    assert_eq!(c.text, md);
    let t = find(&c, "table", "FACT-MD-ROW");
    assert_eq!(t.parts.as_ref().map(Vec::len), Some(2));
}

#[test]
fn notebooks_csv_and_generic_text() {
    let nb = r##"{"nbformat": 4, "nbformat_minor": 5, "metadata": {"language_info": {"name": "python"}},
"cells": [{"cell_type": "markdown", "source": ["# FACT-NB-H\n", "\n", "FACT-NB-P text"]},
{"cell_type": "code", "source": "print('FACT-NB-CODE')", "outputs": [{"output_type": "stream", "text": ["FACT-NB-OUT\n"]}]}]}"##;
    let (o, c) = run_bytes("n.ipynb", nb.as_bytes());
    converted(&o);
    find(&c, "heading", "FACT-NB-H");
    find(&c, "paragraph", "FACT-NB-P");
    let code = find(&c, "code_block", "FACT-NB-CODE");
    assert!(matches!(&code.kind, ElementKind::CodeBlock { language: Some(l) } if &**l == "python"));
    assert_eq!(find(&c, "paragraph", "FACT-NB-OUT").label.as_deref(), Some("output"));

    let (o, c) = run_bytes("s.csv", b"name;value\nFACT-CSV;\"1;5\"\n");
    converted(&o);
    let t = find(&c, "table", "FACT-CSV");
    assert_eq!(c.span_text(t), "name | value\nFACT-CSV | 1;5");

    let (o, c) = run_bytes("notes.zzq", b"FACT-GENERIC words\n");
    assert_eq!(converted(&o), (FormatId::GenericText, ConverterId::GenericText));
    let Outcome::Converted { conversion, .. } = &o else { panic!() };
    assert!(conversion.warnings.iter().any(|w| w.contains("generic text")));
    find(&c, "paragraph", "FACT-GENERIC");
}

#[test]
fn msg_property_streams() {
    // Synthetic: the property-stream layout of [MS-OXMSG], built with cfb.
    let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    let utf16 = |s: &str| s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect::<Vec<u8>>();
    for (name, data) in [
        ("/__substg1.0_0037001F", utf16("FACT-MSG-SUBJECT")),
        ("/__substg1.0_0C1A001F", utf16("Ada Sender")),
        ("/__substg1.0_0E04001F", utf16("Team Inbox")),
        ("/__substg1.0_1000001F", utf16("FACT-MSG-BODY line one\r\n\r\nsecond paragraph")),
    ] {
        cf.create_stream(name).unwrap().write_all(&data).unwrap();
    }
    let mut props = vec![0u8; 32];
    let ft: u64 = (1_931_000_000 + 11_644_473_600) * 10_000_000;
    props.extend_from_slice(&0x0039_0040u32.to_le_bytes());
    props.extend_from_slice(&0u32.to_le_bytes());
    props.extend_from_slice(&ft.to_le_bytes());
    cf.create_stream("/__properties_version1.0").unwrap().write_all(&props).unwrap();
    cf.create_storage("/__attach_version1.0_#00000000").unwrap();
    cf.create_stream("/__attach_version1.0_#00000000/__substg1.0_3707001F")
        .unwrap()
        .write_all(&utf16("FACT-ATT.xlsx"))
        .unwrap();
    cf.flush().unwrap();
    let bytes = cf.into_inner().into_inner();
    let (o, c) = run_bytes("mail.msg", &bytes);
    assert_eq!(converted(&o).0, FormatId::Msg);
    find(&c, "heading", "FACT-MSG-SUBJECT");
    let h = c.span_text(find(&c, "paragraph", "From: Ada Sender"));
    assert!(h.contains("To: Team Inbox") && h.contains("Date: 2031-03-11"), "{h}");
    find(&c, "paragraph", "FACT-MSG-BODY line one");
    find(&c, "paragraph", "FACT-ATT.xlsx");
}

/// The non-UTF-8 files of the eval corpus,
/// encoded the same way, decode to the same text.
#[test]
fn eval_corpus_encodings_decode() {
    let cases: [(&str, &str, &str); 6] = [
        ("cp1252_bericht.txt", "windows-1252", "Prüfbericht Nr. 77: Die Kühlhalle in Großröhrsdorf hielt am Mittwoch nur 9 °C statt 4 °C. Verantwortlich ist Jörg Weißhäupl.\n"),
        ("latin1_note.txt", "iso-8859-1", "Note de service : la cantine de Saint-Étienne-du-Grès ferme à 14 h 30 le vendredi. Responsable : Hélène Garçon-Lefèvre.\n"),
        ("utf16_memo.txt", "utf-16", "Memo: the Ravenscar depot will switch to electric forklifts on 1 October. Contact Bartholomew Quayle.\n"),
        ("shiftjis_memo.txt", "shift_jis", "連絡事項：北浜倉庫の棚卸しは十一月八日に行います。担当は森田慎吾です。\n"),
        ("koi8r_note.txt", "koi8-r", "Склад в Озёрске закрывается на ремонт с 3 по 17 марта. Ответственный: Глеб Ростовцев.\n"),
        ("cp1250_raport.txt", "windows-1250", "Raport: magazyn w Łodzi przyjął 2 450 palet w październiku. Kierownik zmiany: Żaneta Wróblewska.\n"),
    ];
    for (name, enc, text) in cases {
        let bytes = if enc == "utf-16" {
            // Python's "utf-16" codec: a BOM, then little-endian.
            let mut b = vec![0xFF, 0xFE];
            b.extend(text.encode_utf16().flat_map(|u| u.to_le_bytes()));
            b
        } else {
            encoding_rs::Encoding::for_label(enc.as_bytes()).unwrap().encode(text).0.into_owned()
        };
        let (o, c) = run_bytes(name, &bytes);
        let Outcome::Converted { conversion, .. } = &o else { panic!("{name}: {o:?}") };
        assert_eq!(c.text, text, "{name}: {:?}", conversion.encoding);
        let e = conversion.encoding.as_ref().unwrap();
        assert!(e.confidence >= Confidence::Medium, "{name}: {e:?}");
        assert!(conversion.warnings.is_empty(), "{name}: {:?}", conversion.warnings);
    }
}

#[test]
fn garbage_bytes_are_low_confidence_not_silent() {
    // Bytes that decode in every single-byte code page but read as nothing.
    let bytes: Vec<u8> = (0..400u32).map(|i| 0x80 + ((i * 37) % 0x7F) as u8).collect();
    let (o, _) = run_bytes("noise.txt", &bytes);
    match &o {
        Outcome::Converted { conversion, .. } => {
            assert_eq!(conversion.encoding.as_ref().map(|e| e.confidence), Some(Confidence::Low), "{o:?}");
            assert!(conversion.warnings.iter().any(|w| w.contains("low confidence")));
        }
        Outcome::Skipped { reason: SkipReason::Binary, .. } => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn zip_bombs_and_caps_are_typed() {
    let big = "<w:t>x</w:t>".repeat(200_000);
    let doc = format!(r#"<w:document xmlns:w="w"><w:body><w:p><w:r>{big}</w:r></w:p></w:body></w:document>"#);
    let bytes = zip_of(&[("[Content_Types].xml", "<Types/>"), ("word/document.xml", &doc)]);
    let opts = Options { max_member_bytes: 1 << 20, ..Options::default() };
    let mut c = Collected::default();
    let o = convert_bytes(Path::new("bomb.docx"), &bytes, &opts, &mut c);
    assert!(matches!(o, Outcome::Skipped { reason: SkipReason::TooLarge, .. }), "{o:?}");
    let opts = Options { max_text_bytes: 100, ..Options::default() };
    let o = convert_bytes(Path::new("long.txt"), "word ".repeat(100).as_bytes(), &opts, &mut Collected::default());
    assert!(matches!(o, Outcome::Skipped { reason: SkipReason::TooLarge, .. }), "{o:?}");
    let opts = Options { max_file_bytes: 10, ..Options::default() };
    let o = convert_bytes(Path::new("big.txt"), b"more than ten bytes", &opts, &mut Collected::default());
    assert!(matches!(o, Outcome::Skipped { reason: SkipReason::TooLarge, .. }), "{o:?}");
    // A docx missing its body is a failure with a reason, not a panic.
    let bytes = zip_of(&[("word/document.xml", "<w:document xmlns:w=\"w\"/>")]);
    let o = convert_bytes(Path::new("x.docx"), &bytes, &Options::default(), &mut Collected::default());
    assert!(matches!(o, Outcome::Failed { kind: FailureKind::Malformed, .. }), "{o:?}");
}
