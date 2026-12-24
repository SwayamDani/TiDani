# embed

The node's embedding runtime (RFC 0002 §6, phase 2): the model's own
tokenizer, an ONNX Runtime session, pooling, normalisation, and the vector
codes the index stores (§3.3). No torch, no Python, no network at run time.

## API

```rust
let mut opts = embed::Options::new(2);      // intra-op threads, from the governor
opts.variant = embed::Variant::Int8;        // or Fp32
let e = embed::Embedder::load(model_dir, opts)?;

e.embed_documents(&["passage", ...])?;      // Vec<Vec<f32>>, input order, L2-normalised
e.embed_query("question")?;                 // Vec<f32>, query prefix applied
e.count_tokens(text)?;                      // content tokens, no specials, no truncation
e.token_spans(text)?;                       // byte range of each of those tokens
e.document_token_budget()?;                 // max_tokens - specials - document prefix (510 for bge)
e.identity();                               // ModelIdentity, see below
e.reducer(128)?;                            // the shipped projection for the int8 tier

embed::sign_bits(&v);                       // dim/8 bytes; sign_bits_384 -> [u8; 48]
embed::asymmetric_score(&q, &code);         // float query against a sign code
embed::Reducer::code(&r, &v);               // reduce, normalise, int8 (Vec<i8>)
embed::cosine_f32_i8(&q_reduced, &code);    // rescoring score
```

`Options`: `variant`, `intra_threads`, `inter_threads` (1 = sequential
graph), `spin` (ORT worker spinning, off by default), `batch_size` (default 1,
see "Batching"), `max_batch_tokens`, `verify_hashes` (default on). Nothing
sizes a thread pool from the core count: the session gets exactly the threads
it is given, ONNX Runtime's global thread pool is not used, and texts are
tokenised one at a time because the `tokenizers` batch API runs on a rayon
pool sized by the core count.

`Embedder` is `Sync`; forward passes are serialised on an internal lock. ONNX
Runtime allows one environment per process, so the crate creates it on first
load and keeps it (telemetry off); a host that creates its own `ort`
environment first makes `load` fail.

Errors (`embed::Error`, thiserror): `Io`, `Manifest`, `HashMismatch`,
`Tokenizer`, `Runtime`, `Graph`, `Invalid`.

## The model directory

Built at build time by `scripts/build-model.sh OUT_DIR PYTHON` (PYTHON has
`scripts/export-requirements.txt` installed); nodes only
read it.

| File | What |
|---|---|
| `model.onnx` | float32 export, made exactly as the Python aligner makes its own (sentence-transformers ONNX backend, `export=True`) |
| `model.int8.onnx` | the same graph, weights dynamically quantised to int8, per-channel scales (`quantize_dynamic` after `quant_pre_process`) |
| `tokenizer.json` | the model's fast tokenizer as sentence-transformers saves it (Lowercase + BertNormalizer, WordPiece, `[CLS] $A [SEP]`) |
| `reduce-128.bin` | the fixed 384 → 128 projection for the int8 tier |
| `manifest.json` | descriptor, every file with SHA-256 and size, provenance |
| `export-info.json` | exporting tool versions (not read by the crate) |

The descriptor (`ModelDescriptor`) is what defines the embedding space apart
from the weights: `id`, `revision`, `dims`, `max_tokens`, `query_prefix`,
`document_prefix`, `pooling` (`cls` | `mean`), `normalize`. For
`BAAI/bge-small-en-v1.5` it is `ModelDescriptor::bge_small_en_v1_5()`: the
Hugging Face revision `5c38ec7c…`, 384 dims, 512 tokens, CLS pooling,
normalised, **no query prefix** (the aligner calls `encode` on questions and
passages alike; adding BGE's recommended instruction would change the space
and must go through §6.3). A different model is a different manifest; nothing
in the code is specific to BGE.

Every file's SHA-256 is checked on load. A mismatch is `Error::HashMismatch`.

**Identity** (`ModelIdentity`, `Display`):

```text
BAAI/bge-small-en-v1.5@5c38ec7c405ec4b44b94cc5a9bb96e735b38267a/int8/sha256:a15a2dcc…3aca/cfg:3160c56d4de094a6
<id>@<revision>/<variant>/sha256:<inference file>/cfg:<16 hex of sha256(descriptor JSON, tokenizer hash)>
```

`identity().id` and `identity().rev_string()` map to the index's `model_id`
and `model_rev` meta keys; `dims` to `dim`; the reducer's `id()` belongs in
`quantisation`. Two embedders give comparable vectors only if their
identities are equal: float32 and int8 are different spaces.

**Reproducibility.** For fixed tool versions the export is deterministic:
three exports gave the same float32 hash `e0dd1f96…`, and two builds the same
int8 hash `a15a2dcc…`. Across versions it is not: the aligner's own cached
export from 2026-09-02 (older sentence-transformers/optimum) hashes
`289b9315…`, numerically the same model but a different file and therefore a
different identity. A release must build the directory once and pin it as an
artifact; rebuilding it per release would make every node re-embed.

## Tests

```sh
cd node
cargo test -p embed                          # offline: vendored tiny model
EMBED_MODEL_DIR=/path/to/model cargo test --release -p embed --test real_model
```

`testdata/tiny` is a BERT-shaped toy model (16 dims, 24 tokens; about
22 KB together) with the same inputs and output as the real export, its WordPiece
tokenizer, an int8 variant made by the same quantiser, a projection and
reference vectors computed in numpy (`scripts/make_test_model.py`). The tests
check the numpy reference to 1e-5, truncation, padding and batching
invariance (a masked mean inside the toy graph makes a mask bug visible at the
[CLS] position), mean pooling, prefixes, token spans, the identity string,
hash refusal, the shipped projection being bit-identical to its seed, and use
from several threads. `real_model` (skipped without `EMBED_MODEL_DIR`) checks
the descriptor, a semantic ordering, query = document without a prefix,
truncation at 510 content tokens, and the reducer, for both variants.

## Design notes

### Agreement with the Python aligner

The float32 path is the same computation as the old Python aligner's model,
to rounding, and token counts are identical. The aligner's *returned*
vectors differed slightly from its own model because it rounded them to int8
with one scale per call (so a vector even depended on the other texts in
that call); this crate does not reproduce that storage hack. The int8
model's worst texts are short non-English sentences, which tokenise into
many rare word pieces.

### Quantised model

The int8 model quantises weights per output channel and activations
dynamically. Per-tensor weight scales (onnxruntime's default) drift much
further from float32 and are not used. `reduce_range` (7-bit weights, the
setting onnxruntime suggests for AVX2 CPUs without VNNI) and MatMul-only
quantisation were also tried: the first agrees slightly less with float32,
the second keeps the word-embedding table in float and doubles the file.
Per-channel int8 costs little retrieval quality against float32 at exact
search, and less on the sign-bit tier.

**The seeded 128-dimension projection does not work as an int8 tier.**
Rescoring bit-code hits with it is *worse* than the bit codes alone: a
data-independent random projection from 384 to 128 dimensions throws away
too much of this model's geometry. What does work is int8 of the full vector
(384 bytes), which rescores to float quality. So the `Reducer` trait and
`SeededProjection` are implemented, tested and shipped as data, but the
128-d tier is not turned on with this projection. The alternatives are a
full-dimension tier, a projection learned once on a public corpus (PCA)
behind the same trait, or a Matryoshka-trained model (RFC 0002 §6.2).

### Batching

The int8 model's activation scale is computed over the whole input tensor,
so in a batch of several texts each vector depends on its neighbours
(float32: identical). With `batch_size` 1, the default, every text always
gets the same vector. Batching is also not faster for ~400-token chunks on
two cores, and it costs several times the memory: ONNX Runtime's arena keeps
what a large batch allocated. For short texts a large batch is somewhat
faster; it would be worth it for float32 only.

Length buckets (SWA-28). `embed_documents` sorts the texts of one call by
token length and closes a batch before the text that would push its padding
past `max_padding_waste` (default 0.15); padding is masked in attention and
in mean pooling, and each vector is mapped back to its input position
(tests: `batching_does_not_change_vectors`,
`length_buckets_keep_vectors_with_their_texts_and_limit_padding`).
`embed_documents_with_stats` reports batches, real and padded tokens;
`embed-tool bench` prints them (`--max-waste`). Batch 1 has no padding to
save, so the node's ingest stays at batch 1.

### Throughput and memory

The int8 model is about twice as fast as float32 and needs well under half
its memory.

### Binary size

```sh
cd node && cargo build --release -p embed --example size_probe --example size_baseline
ls -l target/release/examples/size_probe target/release/examples/size_baseline
```

`size_probe` loads a model and embeds one query; `size_baseline` is the same
profile without embedding. Almost all of the difference is ONNX Runtime with
every CPU operator; a reduced-operator ONNX Runtime build for these two
models ("Linking") would cut that. The model files are separate from the
binary.

### Model directory built with

```sh
S=<scratch>; PY=<venv with scripts/export-requirements.txt>/bin/python
HF_HUB_OFFLINE=1 node/crates/embed/scripts/build-model.sh $S/model $PY
```

(onnxruntime 1.26.0, onnx 1.22.0, sentence-transformers 5.7.0 for the
export; ONNX Runtime 1.31.0 at inference.)

## Linking

**Choice: ONNX Runtime linked statically**, from the static archive that the
`ort` crate's `download-binaries` feature fetches at **build** time (pyke's
build of ONNX Runtime 1.31.0, SHA-256-pinned inside `ort-sys`; cached in
`~/.cache/ort.pyke.io`). No `libonnxruntime.so`/`.dylib`/`.dll` ships beside
the binary and nothing is fetched at run time. `load-dynamic` was rejected:
it means shipping and locating a second library per platform, which is what
the single-binary rule excludes. The `tokenizers` crate is built without
oniguruma (pure-Rust `fancy-regex`) and without its `http`/`hf-hub` features,
so it adds no C code and cannot download.

Verified on Linux x86-64 only. What the result still depends on:

```text
$ ldd target/release/examples/size_probe
    libc.so.6, libm.so.6, libstdc++.so.6, libgcc_s.so.1
$ objdump -T ... | newest versions
    GLIBC_2.38 (__isoc23_strtol & co., referenced by libonnxruntime.a itself)
    GLIBCXX_3.4.31 (std::string::_M_replace_cold, from libonnxruntime.a)
    GLIBC_2.43 (asinf, coshf … picked up from this build host's libm)
```

So the Linux binary built here needs **glibc ≥ 2.38 and libstdc++ from GCC
13+** (Ubuntu 23.10+, Debian 13+, Fedora 39+); it will not start on Ubuntu
22.04, Debian 12 or RHEL 9. The GLIBC_2.43 math symbols come from linking on
this host and go away when linking on an older one, but the 2.38 and
GLIBCXX_3.4.31 references are inside pyke's archive. pyke's x86-64 build also
requires AVX2 (`ort` prints a warning and the process would die with an
illegal instruction otherwise). For a release that runs on every supported
Linux, build ONNX Runtime from source in the release CI on an old-glibc image
(manylinux_2_28 or similar), with `--build_shared_lib` off, a reduced operator
set for these two models and a baseline ISA without AVX2, link libstdc++
statically, and point `ORT_LIB_PATH` at it (`ort-sys` links a user-provided
static build the same way). Not done here.

Not verified, because there is no such machine here:

- **macOS arm64**: `ort-sys` 2.0.0-rc.15 publishes a static build only with
  the `coreml` feature set; without enabling `ort`'s `coreml` feature the
  build fails to find a matching binary (or needs `lax-feature-matching`).
  CoreML is a system framework, so this still yields one binary, but it is
  untested.
- **macOS x86-64**: no prebuilt binary at all in this `ort-sys` release;
  needs ONNX Runtime built from source.
- **Windows x86-64**: prebuilt only with `directml` (or `webgpu`/`openvino`)
  feature sets, no plain CPU build. A DirectML build depends on
  `DirectML.dll`; whether the system copy is new enough, or it must be
  shipped beside the binary (breaking the single-file rule), is untested.
  Building from source in CI avoids this too.
- **Linux arm64**: a plain static build is published; untested.
- **int8 accuracy on CPUs without VNNI**: this CPU has AVX-VNNI. On AVX2
  without VNNI, ONNX Runtime's U8S8 kernels can saturate; the rejected
  `reduce_range` setting exists for that, and ONNX Runtime also has a run-time
  option for exact (slower) U8U8 kernels. Agreement with float32 has not
  been checked on such a CPU, nor on ARM.

## Bench tool

`src/bin/embed-tool.rs` (not shipped): `make-projection`, `write-manifest`,
`identity`, `embed`, `tokens`, `bench`, `beir`. Usage is in its header.
