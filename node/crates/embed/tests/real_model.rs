//! Tests against the real model directory (built by scripts/build-model.sh).
//! Skipped unless `EMBED_MODEL_DIR` points at it:
//!
//! ```sh
//! EMBED_MODEL_DIR=/path/to/model cargo test -p embed --test real_model
//! ```

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use embed::*;

fn model_dir() -> Option<std::path::PathBuf> {
    match std::env::var_os("EMBED_MODEL_DIR") {
        Some(d) => Some(d.into()),
        None => {
            eprintln!("EMBED_MODEL_DIR not set: skipping real-model test");
            None
        }
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[test]
fn bge_small_descriptor_and_behaviour() {
    let Some(dir) = model_dir() else { return };
    for variant in [Variant::Fp32, Variant::Int8] {
        let mut o = Options::new(2);
        o.variant = variant;
        let e = Embedder::load(&dir, o).unwrap();
        assert_eq!(e.descriptor(), &ModelDescriptor::bge_small_en_v1_5());
        assert_eq!(e.dims(), 384);
        assert_eq!(e.document_token_budget().unwrap(), 510);
        let v = e
            .embed_documents(&[
                "The quarterly budget grew by four percent.",
                "Spending rose 4% in the last quarter.",
                "The cat sat on the mat.",
            ])
            .unwrap();
        for x in &v {
            assert!((dot(x, x) - 1.0).abs() < 1e-4);
        }
        assert!(dot(&v[0], &v[1]) > dot(&v[0], &v[2]) + 0.1, "{variant:?}");
        // No query prefix: a question embeds as the same text would.
        let q = e.embed_query("The cat sat on the mat.").unwrap();
        assert!(dot(&q, &v[2]) > 0.9999, "{variant:?} {}", dot(&q, &v[2]));
        assert_eq!(sign_bits(&q).len(), 48);
        let r = e.reducer(128).unwrap();
        assert_eq!(r.code(&q).len(), 128);
        // Truncation: a text far past 512 tokens embeds like its first 510.
        let long = "budget review ".repeat(600);
        let spans = e.token_spans(&long).unwrap();
        assert!(spans.len() > 510);
        let head = &long[..spans[509].end];
        let a = e.embed_documents(&[&long]).unwrap();
        let b = e.embed_documents(&[head]).unwrap();
        assert!(dot(&a[0], &b[0]) > 0.99999);
    }
}
