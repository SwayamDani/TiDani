//! Builds a benchmark corpus of real text on disk from files already on this
//! machine: public retrieval datasets (prose), source trees (code), the Rust
//! documentation (HTML converted to text) and gettext catalogues (Chinese and
//! Japanese). Nothing is downloaded.
//!
//! Files are chosen in a fixed pseudo-random order per class, so a smaller
//! corpus is a prefix of a larger one and the class mix stays the same.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    Prose,
    Code,
    Html,
    Cjk,
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::Prose => "prose",
            Class::Code => "code",
            Class::Html => "html",
            Class::Cjk => "cjk",
        }
    }
    /// Share of the corpus's chunks. CJK takes what exists up to its share.
    fn share(self) -> f64 {
        match self {
            Class::Prose => 0.45,
            Class::Code => 0.40,
            Class::Html => 0.12,
            Class::Cjk => 0.03,
        }
    }
    /// Characters per chunk: about 400 tokens (RFC 0002 §3.5).
    pub fn chunk_chars(self) -> usize {
        match self {
            Class::Cjk => 600,
            _ => 1600,
        }
    }
}

pub struct Sources {
    pub beir: Vec<PathBuf>,
    pub news_dir: PathBuf,
    pub code_dirs: Vec<PathBuf>,
    pub html_dirs: Vec<PathBuf>,
    pub mo_dirs: Vec<PathBuf>,
}

impl Sources {
    pub fn defaults(repo: &Path) -> Sources {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let beir = home.join("swarm-router-lab/data/beir");
        let rustdoc = home.join(".rustup/toolchains/stable-x86_64-unknown-linux-gnu/share/doc/rust/html");
        Sources {
            beir: ["fiqa", "scifact", "nfcorpus", "arguana"]
                .iter()
                .map(|d| beir.join(d).join(d).join("corpus.jsonl"))
                .collect(),
            news_dir: home.join("swarm/e2e/.runtime/datasets/multihop-rag/corpus"),
            code_dirs: vec![repo.to_path_buf(), PathBuf::from("/usr/lib/python3.14"), home.join(".cargo/registry/src")],
            html_dirs: [
                "book",
                "reference",
                "nomicon",
                "cargo",
                "rustc",
                "edition-guide",
                "embedded-book",
                "rust-by-example",
            ]
            .iter()
            .map(|d| rustdoc.join(d))
            .collect(),
            mo_dirs: ["zh_CN", "zh_TW", "ja"]
                .iter()
                .map(|l| PathBuf::from("/usr/share/locale").join(l).join("LC_MESSAGES"))
                .collect(),
        }
    }
}

/// A candidate document: where it comes from and how to produce its text.
enum Origin {
    File(PathBuf),
    Html(PathBuf),
    Mo(PathBuf),
    /// Lines `[from, to)` of a JSONL file, grouped into one pseudo-file.
    Jsonl(PathBuf, usize, usize),
}

struct Candidate {
    class: Class,
    name: String,
    origin: Origin,
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if matches!(
                &*name,
                "node_modules"
                    | "target"
                    | ".git"
                    | "dist"
                    | "build"
                    | "__pycache__"
                    | ".venv"
                    | ".runtime"
                    | "site-packages"
                    | "vendor"
            ) {
                continue;
            }
            walk(&p, out);
        } else if ft.is_file() {
            out.push(p);
        }
    }
}

fn order_key(name: &str) -> [u8; 8] {
    blake3::hash(name.as_bytes()).as_bytes()[..8].try_into().unwrap()
}

fn candidates(src: &Sources) -> Vec<Candidate> {
    let mut out = Vec::new();
    // Prose: BEIR corpora, grouped into ~16 KB pseudo-files (a notes file, a report).
    for path in &src.beir {
        let Ok(f) = fs::File::open(path) else {
            continue;
        };
        let tag = path.parent().and_then(|p| p.file_name()).unwrap().to_string_lossy().to_string();
        let mut from = 0;
        let mut acc = 0;
        let mut n = 0;
        for line in BufReader::new(f).lines() {
            let len = line.map(|l| l.len()).unwrap_or(0);
            acc += len;
            n += 1;
            if acc >= 16_000 {
                out.push(Candidate {
                    class: Class::Prose,
                    name: format!("prose/{tag}/{from:07}.txt"),
                    origin: Origin::Jsonl(path.clone(), from, n),
                });
                from = n;
                acc = 0;
            }
        }
    }
    let mut files = Vec::new();
    walk(&src.news_dir, &mut files);
    for p in files {
        let name = format!("prose/news/{}", p.file_name().unwrap().to_string_lossy());
        out.push(Candidate { class: Class::Prose, name, origin: Origin::File(p) });
    }
    for (i, dir) in src.code_dirs.iter().enumerate() {
        let mut files = Vec::new();
        walk(dir, &mut files);
        for p in files {
            let ext = p.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
            let class = match ext.as_str() {
                "rs" | "py" | "ts" | "tsx" | "js" | "go" | "c" | "h" | "toml" | "sh" | "css" => Class::Code,
                "md" | "txt" => Class::Prose,
                _ => continue,
            };
            let len = fs::metadata(&p).map(|m| m.len() as usize).unwrap_or(0);
            if !(300..=400_000).contains(&len) {
                continue;
            }
            let rel = p.strip_prefix(dir).unwrap_or(&p).to_string_lossy().to_string();
            let name = format!("{}/src{i}/{rel}", class.name());
            out.push(Candidate { class, name, origin: Origin::File(p) });
        }
    }
    for dir in &src.html_dirs {
        let mut files = Vec::new();
        walk(dir, &mut files);
        for p in files {
            if p.extension().is_some_and(|e| e == "html") {
                let rel = p.strip_prefix(dir.parent().unwrap()).unwrap().to_string_lossy().to_string();
                // Converted text is roughly a third of the HTML.
                out.push(Candidate { class: Class::Html, name: format!("html/{rel}.txt"), origin: Origin::Html(p) });
            }
        }
    }
    for dir in &src.mo_dirs {
        let mut files = Vec::new();
        walk(dir, &mut files);
        let lang = dir.parent().unwrap().file_name().unwrap().to_string_lossy().to_string();
        for p in files {
            if p.extension().is_some_and(|e| e == "mo") {
                let name = format!("cjk/{lang}/{}.txt", p.file_stem().unwrap().to_string_lossy());
                out.push(Candidate { class: Class::Cjk, name, origin: Origin::Mo(p) });
            }
        }
    }
    out.sort_by_key(|a| (a.class, order_key(&a.name)));
    out
}

fn strip_html(html: &str) -> String {
    let body = match (html.find("<main"), html.rfind("</main>")) {
        (Some(s), Some(e)) if e > s => &html[s..e],
        _ => html,
    };
    let mut out = String::with_capacity(body.len() / 2);
    let mut rest = body;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after = &rest[lt..];
        let lower_start: String = after.chars().take(8).collect::<String>().to_ascii_lowercase();
        let skip_to = if lower_start.starts_with("<script") {
            after.find("</script>").map(|i| i + 9)
        } else if lower_start.starts_with("<style") {
            after.find("</style>").map(|i| i + 8)
        } else {
            after.find('>').map(|i| i + 1)
        };
        let tag = &after[..skip_to.unwrap_or(after.len()).min(after.len())];
        if tag.starts_with("<p")
            || tag.starts_with("<br")
            || tag.starts_with("<li")
            || tag.starts_with("<h")
            || tag.starts_with("<div")
            || tag.starts_with("</pre")
        {
            out.push('\n');
        }
        rest = &after[skip_to.unwrap_or(after.len()).min(after.len())..];
    }
    out.push_str(rest);
    let out = out
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");
    let mut cleaned = String::with_capacity(out.len());
    let mut blank = 0;
    for line in out.lines() {
        let t = line.trim_end();
        if t.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        cleaned.push_str(t);
        cleaned.push('\n');
    }
    cleaned
}

fn read_mo(path: &Path) -> Option<String> {
    let b = fs::read(path).ok()?;
    let u32_at = |o: usize| -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) };
    if u32_at(0)? != 0x950412de {
        return None;
    }
    let n = u32_at(8)? as usize;
    let trans = u32_at(16)? as usize;
    let mut out = String::new();
    for i in 0..n {
        let len = u32_at(trans + i * 8)? as usize;
        let off = u32_at(trans + i * 8 + 4)? as usize;
        let s = std::str::from_utf8(b.get(off..off + len)?).ok()?;
        for part in s.split('\0') {
            if part.chars().any(|c| ('\u{3040}'..='\u{9fff}').contains(&c)) {
                out.push_str(part.trim());
                out.push('\n');
            }
        }
    }
    Some(out)
}

fn read_jsonl(path: &Path, from: usize, to: usize) -> Option<String> {
    let f = fs::File::open(path).ok()?;
    let mut out = String::new();
    for line in BufReader::new(f).lines().skip(from).take(to - from) {
        let line = line.ok()?;
        let v: serde_json::Value = serde_json::from_str(&line).ok()?;
        let title = v.get("title").and_then(|t| t.as_str()).unwrap_or("");
        let text = v.get("text").and_then(|t| t.as_str()).unwrap_or("");
        if !title.is_empty() {
            out.push_str(title);
            out.push('\n');
        }
        out.push_str(text);
        out.push_str("\n\n");
    }
    Some(out)
}

fn produce(c: &Candidate) -> Option<String> {
    let text = match &c.origin {
        Origin::File(p) => String::from_utf8(fs::read(p).ok()?).ok()?,
        Origin::Html(p) => strip_html(&String::from_utf8(fs::read(p).ok()?).ok()?),
        Origin::Mo(p) => read_mo(p)?,
        Origin::Jsonl(p, a, b) => read_jsonl(p, *a, *b)?,
    };
    // Admission control in miniature: skip minified or generated-looking files.
    let lines = text.lines().count().max(1);
    if text.len() / lines > 400 && c.class == Class::Code {
        return None;
    }
    if text.trim().len() < 200 {
        return None;
    }
    Some(text)
}

pub struct CorpusFile {
    pub class: Class,
    pub rel: String,
    pub text: String,
    pub chunks: Vec<(usize, usize)>,
}

/// Lists the manifest entries of a corpus written by [`make`], keeping the
/// class mix: each class contributes its share of `max_chunks`, in manifest
/// order. Returns (class, relative path) pairs.
pub fn select(dir: &Path, max_chunks: usize) -> Vec<(Class, String)> {
    let manifest = fs::read_to_string(dir.join("MANIFEST.tsv")).expect("MANIFEST.tsv; run make-corpus first");
    let mut used: BTreeMap<Class, usize> = BTreeMap::new();
    let mut out = Vec::new();
    for line in manifest.lines() {
        let mut parts = line.split('\t');
        let class = match parts.next() {
            Some("prose") => Class::Prose,
            Some("code") => Class::Code,
            Some("html") => Class::Html,
            Some("cjk") => Class::Cjk,
            _ => continue,
        };
        let rel = parts.next().unwrap().to_string();
        let bytes: usize = parts.next().unwrap().parse().unwrap();
        let quota = (max_chunks as f64 * class.share()).round() as usize;
        let u = used.entry(class).or_default();
        if *u >= quota {
            continue;
        }
        // Estimate chunk count from bytes (CJK is ~3 bytes per character).
        let per = if class == Class::Cjk { class.chunk_chars() * 3 } else { class.chunk_chars() };
        *u += bytes.div_ceil(per);
        out.push((class, rel));
    }
    out
}

/// Reads and chunks one corpus file.
pub fn load(dir: &Path, class: Class, rel: &str) -> CorpusFile {
    let text = fs::read_to_string(dir.join(rel)).unwrap();
    let chunks = crate::chunk::chunk(&text, class.chunk_chars());
    CorpusFile { class, rel: rel.to_string(), text, chunks }
}

/// Writes the corpus under `out` and returns per-class (files, chars, est. chunks).
pub fn make(
    src: &Sources,
    out: &Path,
    target_chunks: usize,
) -> std::io::Result<BTreeMap<&'static str, (usize, usize, usize)>> {
    let cands = candidates(src);
    let mut stats: BTreeMap<&'static str, (usize, usize, usize)> = BTreeMap::new();
    let mut manifest = fs::File::create(out.join("MANIFEST.tsv")).or_else(|_| {
        fs::create_dir_all(out)?;
        fs::File::create(out.join("MANIFEST.tsv"))
    })?;
    for class in [Class::Prose, Class::Code, Class::Html, Class::Cjk] {
        let quota = (target_chunks as f64 * class.share()).round() as usize;
        let mut chunks = 0usize;
        for c in cands.iter().filter(|c| c.class == class) {
            if chunks >= quota {
                break;
            }
            let Some(text) = produce(c) else { continue };
            let n_chars = text.chars().count();
            let n_chunks = n_chars.div_ceil(class.chunk_chars());
            let path = out.join(&c.name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, &text)?;
            writeln!(manifest, "{}\t{}\t{}", class.name(), c.name, text.len())?;
            chunks += n_chunks;
            let e = stats.entry(class.name()).or_default();
            e.0 += 1;
            e.1 += n_chars;
            e.2 += n_chunks;
        }
    }
    Ok(stats)
}
