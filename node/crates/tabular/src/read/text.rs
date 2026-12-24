//! Delimited text (CSV, TSV, semicolon- and pipe-separated): encoding and
//! delimiter detection, then a streaming record reader. Nothing but the
//! sniffing sample (64 KiB) and one record is held at a time.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use encoding_rs::{CoderResult, Decoder, Encoding, UTF_16BE, UTF_16LE, UTF_8};

use super::{Cell, Flow, Merge, ReadLimits, ReadNotes, Row, SheetInfo, Source};
use crate::error::Result;

const SAMPLE_BYTES: usize = 64 << 10;

/// The encoding of a byte prefix: BOM first, then strict UTF-8, then a statistical guess.
/// Returns the encoding and whether it was a guess.
pub fn detect_encoding(prefix: &[u8], complete: bool) -> (&'static Encoding, bool) {
    if let Some((enc, _)) = Encoding::for_bom(prefix) {
        return (enc, false);
    }
    // UTF-16 without a BOM: many zero bytes in alternate positions.
    if prefix.len() >= 4 {
        let even_zero = prefix.iter().step_by(2).filter(|b| **b == 0).count();
        let odd_zero = prefix.iter().skip(1).step_by(2).filter(|b| **b == 0).count();
        let half = prefix.len() / 2;
        if odd_zero * 10 > half * 6 && even_zero * 10 < half {
            return (UTF_16LE, true);
        }
        if even_zero * 10 > half * 6 && odd_zero * 10 < half {
            return (UTF_16BE, true);
        }
    }
    match std::str::from_utf8(prefix) {
        Ok(_) => return (UTF_8, false),
        // A multi-byte sequence cut by the end of the sample is still UTF-8.
        Err(e) if !complete && e.error_len().is_none() => return (UTF_8, false),
        Err(_) => {}
    }
    let mut det = chardetng::EncodingDetector::new();
    det.feed(prefix, complete);
    (det.guess(None, false), true)
}

/// A `Read` that decodes any encoding to UTF-8 as it goes.
struct DecodeReader<R> {
    inner: R,
    decoder: Decoder,
    inbuf: Vec<u8>,
    in_start: usize,
    in_end: usize,
    eof: bool,
    finished: bool,
    replaced: bool,
    pending: Vec<u8>,
}

impl<R: Read> DecodeReader<R> {
    fn new(inner: R, enc: &'static Encoding) -> Self {
        DecodeReader {
            inner,
            decoder: enc.new_decoder_with_bom_removal(),
            inbuf: vec![0; 16 << 10],
            in_start: 0,
            in_end: 0,
            eof: false,
            finished: false,
            replaced: false,
            pending: Vec::new(),
        }
    }
}

impl<R: Read> Read for DecodeReader<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        // encoding_rs needs room for at least one character; hand out what a
        // previous small read left over first.
        if !self.pending.is_empty() {
            let n = self.pending.len().min(out.len());
            out[..n].copy_from_slice(&self.pending[..n]);
            self.pending.drain(..n);
            return Ok(n);
        }
        if out.len() < 4 {
            let mut tmp = [0u8; 4];
            let n = self.read(&mut tmp)?;
            let k = n.min(out.len());
            out[..k].copy_from_slice(&tmp[..k]);
            self.pending.extend_from_slice(&tmp[k..n]);
            return Ok(k);
        }
        loop {
            if self.finished {
                return Ok(0);
            }
            if self.in_start == self.in_end && !self.eof {
                let n = self.inner.read(&mut self.inbuf)?;
                self.in_start = 0;
                self.in_end = n;
                if n == 0 {
                    self.eof = true;
                }
            }
            let src = &self.inbuf[self.in_start..self.in_end];
            let (res, read, written, replaced) = self.decoder.decode_to_utf8(src, out, self.eof);
            self.in_start += read;
            self.replaced |= replaced;
            if self.eof && res == CoderResult::InputEmpty && self.in_start == self.in_end {
                self.finished = written == 0;
                if written == 0 {
                    return Ok(0);
                }
            }
            if written > 0 {
                return Ok(written);
            }
        }
    }
}

/// Most bytes one record may hold before the file is refused (a quote that never closes).
const MAX_RECORD_BYTES: usize = 64 << 20;

/// A streaming RFC 4180 record reader that reports the line each record starts
/// on and keeps blank lines (as records with one empty field). Quotes open a
/// field only at its start; a doubled quote inside is a literal quote; text
/// after a closing quote is kept. Parsing is on bytes: every byte it looks
/// for is ASCII, which never occurs inside a UTF-8 multi-byte sequence.
pub struct RecordReader<R> {
    inner: R,
    delimiter: u8,
    line: u32,
}

impl<R: std::io::BufRead> RecordReader<R> {
    /// Read records of `inner` split on `delimiter`.
    pub fn new(inner: R, delimiter: u8) -> Self {
        RecordReader { inner, delimiter, line: 1 }
    }

    fn next_byte(&mut self) -> std::io::Result<Option<u8>> {
        let buf = self.inner.fill_buf()?;
        let Some(&b) = buf.first() else { return Ok(None) };
        self.inner.consume(1);
        Ok(Some(b))
    }

    fn peek(&mut self) -> std::io::Result<Option<u8>> {
        Ok(self.inner.fill_buf()?.first().copied())
    }

    /// The next record into `fields`; returns the line it starts on, or `None` at the end.
    pub fn next_record(&mut self, fields: &mut Vec<String>) -> std::io::Result<Option<u32>> {
        fields.clear();
        let start = self.line;
        let mut field: Vec<u8> = Vec::new();
        let mut in_quotes = false;
        let mut started = false;
        let mut total = 0usize;
        let push = |fields: &mut Vec<String>, field: &mut Vec<u8>| {
            fields.push(String::from_utf8_lossy(field).into_owned());
            field.clear();
        };
        loop {
            let Some(b) = self.next_byte()? else {
                if !started {
                    return Ok(None);
                }
                push(fields, &mut field);
                return Ok(Some(start));
            };
            started = true;
            total += 1;
            if total > MAX_RECORD_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "a record is longer than 64 MiB (unclosed quote?)",
                ));
            }
            if in_quotes {
                if b == b'"' {
                    if self.peek()? == Some(b'"') {
                        self.next_byte()?;
                        field.push(b'"');
                    } else {
                        in_quotes = false;
                    }
                } else {
                    if b == b'\n' {
                        self.line += 1;
                    }
                    field.push(b);
                }
                continue;
            }
            match b {
                d if d == self.delimiter => push(fields, &mut field),
                b'"' if field.iter().all(|c| *c == b' ') => {
                    field.clear();
                    in_quotes = true;
                }
                b'\r' | b'\n' => {
                    if b == b'\r' && self.peek()? == Some(b'\n') {
                        self.next_byte()?;
                    }
                    self.line += 1;
                    push(fields, &mut field);
                    return Ok(Some(start));
                }
                _ => field.push(b),
            }
        }
    }
}

/// Pick the delimiter that splits the sample's records most consistently.
pub fn sniff_delimiter(sample: &str, prefer_tab: bool) -> u8 {
    let mut candidates: Vec<u8> = vec![b',', b'\t', b';', b'|'];
    if prefer_tab {
        candidates.swap(0, 1);
    }
    let mut best: Option<(f64, usize, u8)> = None;
    for &d in &candidates {
        let mut rdr = RecordReader::new(sample.as_bytes(), d);
        let mut counts: Vec<usize> = Vec::new();
        let mut rec = Vec::new();
        for _ in 0..60 {
            let Ok(Some(_)) = rdr.next_record(&mut rec) else { break };
            if rec.iter().all(|f| f.trim().is_empty()) {
                continue;
            }
            counts.push(rec.len());
        }
        if counts.is_empty() {
            continue;
        }
        let mut freq: std::collections::BTreeMap<usize, usize> = Default::default();
        for c in &counts {
            *freq.entry(*c).or_default() += 1;
        }
        let Some((&modal, &n)) = freq.iter().max_by_key(|(k, v)| (**v, **k)) else { continue };
        if modal < 2 {
            continue;
        }
        let score = n as f64 / counts.len() as f64;
        let better = match best {
            None => true,
            Some((s, m, _)) => score > s + 1e-9 || ((score - s).abs() < 1e-9 && modal > m),
        };
        if better {
            best = Some((score, modal, d));
        }
    }
    best.map(|b| b.2).unwrap_or(if prefer_tab { b'\t' } else { b',' })
}

/// A delimited text file as a one-sheet source.
pub struct DelimitedSource {
    path: PathBuf,
    encoding: &'static Encoding,
    delimiter: u8,
    sheets: Vec<SheetInfo>,
    limits: ReadLimits,
    notes: ReadNotes,
    /// The bytes, when the source reads a snapshot instead of the file.
    bytes: Option<Arc<[u8]>>,
}

fn delimiter_name(d: u8) -> String {
    match d {
        b'\t' => "tab".into(),
        b',' => "comma".into(),
        b';' => "semicolon".into(),
        b'|' => "pipe".into(),
        other => format!("'{}'", other as char),
    }
}

impl DelimitedSource {
    /// Open and sniff `path`.
    pub fn open(path: &Path, limits: ReadLimits) -> Result<Self> {
        Self::sniff(path, Box::new(File::open(path)?), None, limits)
    }

    /// Read `bytes`, a snapshot of the file at `path` (whose name gives only the
    /// extension and the sheet name).
    pub fn from_bytes(path: &Path, bytes: Arc<[u8]>, limits: ReadLimits) -> Result<Self> {
        Self::sniff(path, Box::new(std::io::Cursor::new(bytes.clone())), Some(bytes), limits)
    }

    fn sniff(path: &Path, mut f: Box<dyn Read>, bytes: Option<Arc<[u8]>>, limits: ReadLimits) -> Result<Self> {
        let mut prefix = vec![0u8; SAMPLE_BYTES];
        let mut n = 0;
        while n < prefix.len() {
            let k = f.read(&mut prefix[n..])?;
            if k == 0 {
                break;
            }
            n += k;
        }
        prefix.truncate(n);
        let complete = n < SAMPLE_BYTES;
        let (encoding, guessed) = detect_encoding(&prefix, complete);
        let (sample, _, _) = encoding.decode(&prefix);
        let mut sample = sample.into_owned();
        if !complete {
            if let Some(pos) = sample.rfind('\n') {
                sample.truncate(pos + 1);
            }
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let delimiter = sniff_delimiter(&sample, ext == "tsv" || ext == "tab");
        let mut notes = ReadNotes::default();
        notes.facts.push(format!("encoding {}", encoding.name()));
        notes.facts.push(format!("delimiter {}", delimiter_name(delimiter)));
        if guessed {
            notes.warnings.push(format!(
                "text encoding is not declared and is not UTF-8; read as {} (a statistical guess)",
                encoding.name()
            ));
        }
        let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("data").to_string();
        Ok(DelimitedSource {
            path: path.to_path_buf(),
            encoding,
            delimiter,
            sheets: vec![SheetInfo { name, index: 0, hidden: false, no_cells: false }],
            limits,
            notes,
            bytes,
        })
    }

    /// The detected delimiter.
    pub fn delimiter(&self) -> u8 {
        self.delimiter
    }

    /// The detected encoding.
    pub fn encoding(&self) -> &'static Encoding {
        self.encoding
    }
}

impl Source for DelimitedSource {
    fn sheets(&self) -> &[SheetInfo] {
        &self.sheets
    }

    fn merges(&mut self, _sheet: usize) -> Result<Vec<Merge>> {
        Ok(Vec::new())
    }

    fn scan(&mut self, _sheet: usize, f: &mut dyn FnMut(Row) -> Result<Flow>) -> Result<()> {
        let file: Box<dyn Read> = match &self.bytes {
            Some(b) => Box::new(std::io::Cursor::new(b.clone())),
            None => Box::new(BufReader::new(File::open(&self.path)?)),
        };
        let mut dec = DecodeReader::new(file, self.encoding);
        let mut rdr = RecordReader::new(BufReader::with_capacity(64 << 10, &mut dec), self.delimiter);
        let mut rec = Vec::new();
        let (mut cut_cols, mut cut_cells) = (false, false);
        while let Some(number) = rdr.next_record(&mut rec)? {
            let mut cells = Vec::with_capacity(rec.len().min(self.limits.max_columns));
            for (i, field) in rec.iter().enumerate() {
                if i >= self.limits.max_columns {
                    cut_cols = true;
                    break;
                }
                let mut s = field.to_string();
                if s.len() > self.limits.max_cell_bytes {
                    let mut end = self.limits.max_cell_bytes;
                    while !s.is_char_boundary(end) {
                        end -= 1;
                    }
                    s.truncate(end);
                    cut_cells = true;
                }
                cells.push(if s.trim().is_empty() { Cell::Empty } else { Cell::Text(s) });
            }
            if f(Row { number, cells })? == Flow::Stop {
                break;
            }
        }
        drop(rdr);
        let mut add = |w: String| {
            if !self.notes.warnings.contains(&w) {
                self.notes.warnings.push(w);
            }
        };
        if dec.replaced {
            add(format!("some bytes are not valid {}; they were replaced with U+FFFD", self.encoding.name()));
        }
        if cut_cols {
            add(format!("columns past {} were dropped", self.limits.max_columns));
        }
        if cut_cells {
            add(format!("cells longer than {} bytes were cut", self.limits.max_cell_bytes));
        }
        Ok(())
    }

    fn notes(&self) -> ReadNotes {
        self.notes.clone()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn delimiters() {
        assert_eq!(sniff_delimiter("a,b,c\n1,2,3\n", false), b',');
        assert_eq!(sniff_delimiter("a;b;c\n1,5;2;3\n4;5,5;6\n", false), b';');
        assert_eq!(sniff_delimiter("a\tb\n1\t2\n", false), b'\t');
        assert_eq!(sniff_delimiter("a|b|c\n\"x|y\"|2|3\n", false), b'|');
        assert_eq!(sniff_delimiter("\"a, b\",c\n\"1,2\",3\n", false), b',');
        assert_eq!(sniff_delimiter("single\ncolumn\n", true), b'\t');
    }

    #[test]
    fn records_keep_lines_and_quotes() {
        let text = "a,\"b,1\",c\r\n\n\"multi\nline\",\"he said \"\"hi\"\"\"\nlast";
        let mut r = RecordReader::new(text.as_bytes(), b',');
        let mut f = Vec::new();
        assert_eq!(r.next_record(&mut f).unwrap(), Some(1));
        assert_eq!(f, ["a", "b,1", "c"]);
        assert_eq!(r.next_record(&mut f).unwrap(), Some(2));
        assert_eq!(f, [""]);
        assert_eq!(r.next_record(&mut f).unwrap(), Some(3));
        assert_eq!(f, ["multi\nline", "he said \"hi\""]);
        assert_eq!(r.next_record(&mut f).unwrap(), Some(5));
        assert_eq!(f, ["last"]);
        assert_eq!(r.next_record(&mut f).unwrap(), None);
    }

    #[test]
    fn encodings() {
        assert_eq!(detect_encoding("héllo".as_bytes(), true).0, UTF_8);
        assert_eq!(detect_encoding(b"\xEF\xBB\xBFabc", true), (UTF_8, false));
        assert_eq!(detect_encoding(b"\xFF\xFEa\x00b\x00", true).0, UTF_16LE);
        let latin = b"Caf\xe9 cr\xe8me, d\xe9j\xe0 vu, na\xefve r\xe9sum\xe9 fa\xe7ade";
        let (enc, guessed) = detect_encoding(latin, true);
        assert!(guessed);
        assert_eq!(enc.decode(latin).0, "Café crème, déjà vu, naïve résumé façade");
    }

    #[test]
    fn decodes_while_streaming() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.csv");
        // UTF-16LE with a BOM, built by hand (encoding_rs encodes to UTF-16 as UTF-8, per the spec).
        let mut raw = vec![0xFF, 0xFE];
        for u in "name;city\nZoë;Köln\n\nÅsa;Malmö\n".encode_utf16() {
            raw.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&p, raw).unwrap();
        let mut src = DelimitedSource::open(&p, ReadLimits::default()).unwrap();
        assert_eq!(src.delimiter(), b';');
        let mut rows = Vec::new();
        src.scan(0, &mut |r| {
            rows.push(r);
            Ok(Flow::Continue)
        })
        .unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[1].cells, vec![Cell::Text("Zoë".into()), Cell::Text("Köln".into())]);
        assert!(rows[2].is_blank(), "blank lines are rows");
        assert_eq!(rows[3].number, 4);
    }
}
