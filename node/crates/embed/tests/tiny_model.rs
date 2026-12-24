//! Tests against the vendored tiny model (testdata/tiny), so they run
//! offline. Reference vectors come from numpy (scripts/make_test_model.py).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use embed::*;
use std::path::{Path, PathBuf};

fn tiny() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/tiny")
}

fn opts(variant: Variant) -> Options {
    let mut o = Options::new(1);
    o.variant = variant;
    o
}

struct Ref {
    text: String,
    ids: Vec<u32>,
    vec: Vec<f32>,
}

fn reference() -> Vec<Ref> {
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(tiny().join("reference.json")).unwrap()).unwrap();
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| Ref {
            text: r["text"].as_str().unwrap().into(),
            ids: r["ids"].as_array().unwrap().iter().map(|x| x.as_u64().unwrap() as u32).collect(),
            vec: r["cls_normalized"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect(),
        })
        .collect()
}

fn max_abs_diff(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

fn cos(a: &[f32], b: &[f32]) -> f32 {
    let d: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    d / (a.iter().map(|x| x * x).sum::<f32>().sqrt() * b.iter().map(|x| x * x).sum::<f32>().sqrt())
}

/// Copies the tiny model to a temp dir, letting the test edit the manifest.
fn copy_tiny(edit: impl FnOnce(&mut Manifest)) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for f in std::fs::read_dir(tiny()).unwrap() {
        let f = f.unwrap();
        std::fs::copy(f.path(), d.path().join(f.file_name())).unwrap();
    }
    let mut m = Manifest::read(d.path()).unwrap();
    edit(&mut m);
    m.write(d.path()).unwrap();
    d
}

#[test]
fn matches_numpy_reference() {
    let e = Embedder::load(tiny(), opts(Variant::Fp32)).unwrap();
    let refs = reference();
    assert!(refs.iter().any(|r| r.ids.len() == 24), "a truncated case");
    assert!(refs.iter().any(|r| r.text.is_empty()), "an empty text");
    let texts: Vec<&str> = refs.iter().map(|r| r.text.as_str()).collect();
    let got = e.embed_documents(&texts).unwrap();
    for (r, g) in refs.iter().zip(&got) {
        let d = max_abs_diff(&r.vec, g);
        assert!(d < 1e-5, "{:?}: max diff {d}", r.text);
        let norm: f32 = g.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5);
    }
}

#[test]
fn batching_does_not_change_vectors() {
    let refs = reference();
    let texts: Vec<&str> = refs.iter().map(|r| r.text.as_str()).collect();
    let all = Embedder::load(tiny(), opts(Variant::Fp32)).unwrap().embed_documents(&texts).unwrap();
    for (batch, max_tokens) in [(1, 24), (2, 24), (3, 48), (100, 1000)] {
        let mut o = opts(Variant::Fp32);
        o.batch_size = batch;
        o.max_batch_tokens = max_tokens;
        o.max_padding_waste = 1.0;
        let e = Embedder::load(tiny(), o).unwrap();
        let got = e.embed_documents(&texts).unwrap();
        for (a, b) in all.iter().zip(&got) {
            assert!(max_abs_diff(a, b) < 1e-6, "batch {batch}/{max_tokens}");
        }
        // One at a time, in reverse: order is the caller's.
        for (i, t) in texts.iter().enumerate().rev() {
            let one = e.embed_documents(&[t]).unwrap();
            assert!(max_abs_diff(&all[i], &one[0]) < 1e-6);
        }
    }
    assert!(Embedder::load(tiny(), opts(Variant::Fp32)).unwrap().embed_documents(&[]).unwrap().is_empty());
}

#[test]
fn length_buckets_keep_vectors_with_their_texts_and_limit_padding() {
    let refs = reference();
    // Distinct texts of many lengths, in a scrambled order, repeated so batches fill.
    let mut texts: Vec<String> = Vec::new();
    for i in 0..6 {
        for r in &refs {
            texts.push(format!("{} {}", r.text, "tok ".repeat(i * 3 + r.text.len() % 5)));
        }
    }
    let refs_: Vec<&str> = texts.iter().map(|s| s.as_str()).collect();
    let single = Embedder::load(tiny(), opts(Variant::Fp32)).unwrap().embed_documents(&refs_).unwrap();
    let mut worst = 0.0f64;
    for waste in [0.0f32, 0.15, 1.0] {
        let mut o = opts(Variant::Fp32);
        o.batch_size = 8;
        o.max_padding_waste = waste;
        let e = Embedder::load(tiny(), o).unwrap();
        let (got, stats) = e.embed_documents_with_stats(&refs_).unwrap();
        assert_eq!(got.len(), single.len());
        for (i, (a, b)) in single.iter().zip(&got).enumerate() {
            assert!(max_abs_diff(a, b) < 1e-5, "text {i} got another text's vector (waste {waste})");
        }
        // The limit holds batch by batch, so overall too (a lone text pads nothing).
        assert!(stats.padding_ratio() <= f64::from(waste) + 1e-9, "waste {waste}: {}", stats.padding_ratio());
        if waste == 1.0 {
            worst = stats.padding_ratio();
        }
        if waste == 0.0 {
            assert_eq!(stats.padded_tokens, stats.real_tokens);
        }
    }
    assert!(worst >= 0.0);
}

#[test]
fn int8_variant_is_close_and_has_its_own_identity() {
    let refs = reference();
    let texts: Vec<&str> = refs.iter().map(|r| r.text.as_str()).collect();
    let f = Embedder::load(tiny(), opts(Variant::Fp32)).unwrap();
    let q = Embedder::load(tiny(), opts(Variant::Int8)).unwrap();
    let a = f.embed_documents(&texts).unwrap();
    let b = q.embed_documents(&texts).unwrap();
    for (x, y) in a.iter().zip(&b) {
        assert!(cos(x, y) > 0.98, "cosine {}", cos(x, y));
    }
    assert_ne!(f.identity(), q.identity());
    assert_eq!(f.identity().config, q.identity().config);
}

#[test]
fn identity_is_stable() {
    // Changing this string changes every index's recorded model: only on
    // purpose (a format change of the identity, or new test model files).
    let e = Embedder::load(tiny(), opts(Variant::Int8)).unwrap();
    assert_eq!(
        e.identity().to_string(),
        "swarm/tiny-test@1/int8/sha256:b5c8579dabae8f8ebc8753eb8220207fc9a8f3b40d2d614ee413f6cc3fb30a09/cfg:78a245d6929a344e"
    );
    assert_eq!(e.identity().id, "swarm/tiny-test");
    assert!(e.identity().rev_string().starts_with("1/int8/sha256:"));
    assert_eq!(e.dims(), 16);
}

#[test]
fn descriptor_change_changes_identity() {
    let base = Embedder::load(tiny(), opts(Variant::Int8)).unwrap();
    let d = copy_tiny(|m| m.model.query_prefix = "query: ".into());
    let other = Embedder::load(d.path(), opts(Variant::Int8)).unwrap();
    assert_eq!(base.identity().model_sha256, other.identity().model_sha256);
    assert_ne!(base.identity().config, other.identity().config);
}

#[test]
fn hash_mismatch_is_refused() {
    let d = copy_tiny(|_| {});
    let model = d.path().join("model.onnx");
    let mut bytes = std::fs::read(&model).unwrap();
    // Flip a byte inside a weight: still a valid ONNX file.
    let n = bytes.len();
    bytes[n / 3] ^= 1;
    std::fs::write(&model, bytes).unwrap();
    match Embedder::load(d.path(), opts(Variant::Fp32)) {
        Err(Error::HashMismatch { path, .. }) => assert!(path.ends_with("model.onnx")),
        other => panic!("expected HashMismatch, got {other:?}"),
    }
    let mut o = opts(Variant::Fp32);
    o.verify_hashes = false;
    assert!(Embedder::load(d.path(), o).is_ok());
}

#[test]
fn bad_options_and_missing_files() {
    let mut o = opts(Variant::Fp32);
    o.intra_threads = 0;
    assert!(matches!(Embedder::load(tiny(), o), Err(Error::Invalid(_))));
    let mut o = opts(Variant::Fp32);
    o.max_batch_tokens = 10;
    assert!(matches!(Embedder::load(tiny(), o), Err(Error::Invalid(_))));
    let empty = tempfile::tempdir().unwrap();
    assert!(matches!(Embedder::load(empty.path(), opts(Variant::Fp32)), Err(Error::Io { .. })));
    let d = copy_tiny(|m| {
        m.variants.remove(&Variant::Int8);
    });
    assert!(matches!(Embedder::load(d.path(), opts(Variant::Int8)), Err(Error::Manifest { .. })));
    let d = copy_tiny(|m| m.format = 99);
    assert!(matches!(Embedder::load(d.path(), opts(Variant::Int8)), Err(Error::Manifest { .. })));
}

#[test]
fn token_counts_and_spans() {
    let e = Embedder::load(tiny(), opts(Variant::Fp32)).unwrap();
    for r in reference() {
        let n = e.count_tokens(&r.text).unwrap();
        if r.ids.len() < 24 {
            assert_eq!(n + 2, r.ids.len(), "{:?}", r.text);
        } else {
            assert!(n + 2 > 24, "truncated text counts all its tokens");
        }
        let spans = e.token_spans(&r.text).unwrap();
        assert_eq!(spans.len(), n);
        for s in &spans {
            assert!(s.start <= s.end && s.end <= r.text.len());
            assert!(r.text.is_char_boundary(s.start) && r.text.is_char_boundary(s.end));
        }
    }
    let text = "Budget review";
    let spans = e.token_spans(text).unwrap();
    assert_eq!(&text[spans[0].clone()], "Budget");
    assert_eq!(&text[spans[1].clone()], "review");
    assert_eq!(e.document_token_budget().unwrap(), 22);
}

#[test]
fn prefixes_are_applied() {
    let d = copy_tiny(|m| {
        m.model.query_prefix = "search the ".into();
        m.model.document_prefix = "file ".into();
    });
    let e = Embedder::load(d.path(), opts(Variant::Fp32)).unwrap();
    let plain = Embedder::load(tiny(), opts(Variant::Fp32)).unwrap();
    let q = e.embed_query("budget").unwrap();
    let want = plain.embed_documents(&["search the budget"]).unwrap();
    assert!(max_abs_diff(&q, &want[0]) < 1e-6);
    let doc = e.embed_documents(&["budget"]).unwrap();
    let want = plain.embed_documents(&["file budget"]).unwrap();
    assert!(max_abs_diff(&doc[0], &want[0]) < 1e-6);
    assert_eq!(e.document_token_budget().unwrap(), 21);
}

#[test]
fn mean_pooling_ignores_padding() {
    let d = copy_tiny(|m| m.model.pooling = Pooling::Mean);
    let e = Embedder::load(d.path(), opts(Variant::Fp32)).unwrap();
    let cls = Embedder::load(tiny(), opts(Variant::Fp32)).unwrap();
    let texts = ["a", "the quarterly budget review grew by four percent"];
    let both = e.embed_documents(&texts).unwrap();
    let alone = e.embed_documents(&texts[..1]).unwrap();
    assert!(max_abs_diff(&both[0], &alone[0]) < 1e-6);
    assert!(max_abs_diff(&both[0], &cls.embed_documents(&texts[..1]).unwrap()[0]) > 1e-3);
}

#[test]
fn reducer_ships_with_the_model() {
    let e = Embedder::load(tiny(), opts(Variant::Fp32)).unwrap();
    let r = e.reducer(8).unwrap();
    assert_eq!((r.input_dims(), r.output_dims(), r.seed()), (16, 8, 7));
    // The shipped file is exactly what the generator makes from its seed.
    let again = SeededProjection::generate(7, 16, 8).unwrap();
    assert_eq!(again.to_bytes(), std::fs::read(tiny().join("reduce-8.bin")).unwrap());
    let v = e.embed_documents(&["budget review"]).unwrap().remove(0);
    let code = r.code(&v);
    assert_eq!(code.len(), 8);
    assert!(cosine_f32_i8(&r.reduce(&v), &code) > 0.999);
    assert!(e.reducer(4).is_err());
    assert_eq!(sign_bits(&v).len(), 2);
}

#[test]
fn concurrent_use_from_threads() {
    let e = std::sync::Arc::new(Embedder::load(tiny(), opts(Variant::Int8)).unwrap());
    let want = e.embed_query("budget grew").unwrap();
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let e = e.clone();
            std::thread::spawn(move || e.embed_query("budget grew").unwrap())
        })
        .collect();
    for h in handles {
        assert!(max_abs_diff(&h.join().unwrap(), &want) < 1e-6);
    }
}
