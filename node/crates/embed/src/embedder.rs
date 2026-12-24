//! The embedder: tokenizer, ONNX Runtime session, pooling, normalisation.

use crate::error::{Error, Result};
use crate::model::{verified_path, Manifest, ModelDescriptor, ModelIdentity, Pooling, Variant};
use crate::quant::SeededProjection;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{Session, SessionInputValue};
use ort::value::Tensor;
use std::borrow::Cow;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tokenizers::{Tokenizer, TruncationDirection, TruncationParams, TruncationStrategy};

/// How to load and run the model. Thread counts are explicit: the caller
/// (the resource governor, RFC §5.5) decides them; nothing here sizes a pool
/// from the core count.
#[derive(Debug, Clone)]
pub struct Options {
    /// Inference file to run.
    pub variant: Variant,
    /// ONNX Runtime intra-op threads (threads inside one operator). This is
    /// the one that matters for an encoder. At least 1.
    pub intra_threads: usize,
    /// ONNX Runtime inter-op threads. With 1 the graph runs sequentially;
    /// above 1 the parallel executor is enabled with that many threads.
    pub inter_threads: usize,
    /// Let idle ONNX Runtime worker threads spin before sleeping. Faster for
    /// back-to-back batches, but burns CPU while waiting; off by default for
    /// background ingest.
    pub spin: bool,
    /// Most texts in one forward pass. Default 1, for two reasons
    /// (README, "Batching"):
    ///
    /// - The int8 model quantises activations with one scale per tensor,
    ///   computed over the whole batch, so with batches above 1 a text's
    ///   vector depends on the other texts in its batch.
    ///   With 1, a text always gets the same vector, at ingest and at query.
    /// - On two cores, ~400-token chunks are not faster in batches, and peak
    ///   memory grows several times with the batch. Batching helps only short
    ///   texts (float32-safe).
    pub batch_size: usize,
    /// Most padded tokens (`texts × longest`) in one forward pass. Bounds
    /// the activation memory of a batch when `batch_size` is above 1.
    pub max_batch_tokens: usize,
    /// Most padding a batch may carry, as a share of its padded tokens
    /// (`1 - real / (texts × longest)`). Texts are sorted by length and a
    /// batch is closed before the text that would push its padding past
    /// this, so a short text never rides with a long one. 0 gives batches
    /// of equal length only; 1 turns the limit off. Default 0.15.
    pub max_padding_waste: f32,
    /// Check every model file's SHA-256 against the manifest on load.
    pub verify_hashes: bool,
}

impl Options {
    /// Defaults with `intra_threads` threads.
    pub fn new(intra_threads: usize) -> Self {
        Options {
            variant: Variant::Int8,
            intra_threads,
            inter_threads: 1,
            spin: false,
            batch_size: 1,
            max_batch_tokens: 8 * 1024,
            max_padding_waste: 0.15,
            verify_hashes: true,
        }
    }
}

impl Default for Options {
    /// One thread, int8 model.
    fn default() -> Self {
        Options::new(1)
    }
}

/// A loaded embedding model. `Sync`: one instance serves ingest and queries;
/// forward passes are serialised on an internal lock, so give concurrent
/// work its own instance if it must run in parallel.
pub struct Embedder {
    dir: PathBuf,
    manifest: Manifest,
    identity: ModelIdentity,
    options: Options,
    /// Truncates to `max_tokens`, adds special tokens; for embedding.
    encoder: Tokenizer,
    /// No truncation; for counting and offsets.
    counter: Tokenizer,
    special_tokens: usize,
    has_token_types: bool,
    output: String,
    session: Mutex<Session>,
}

impl std::fmt::Debug for Embedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Embedder")
            .field("dir", &self.dir)
            .field("identity", &self.identity.to_string())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// What one `embed_documents_with_stats` call ran.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BatchStats {
    /// Forward passes.
    pub batches: usize,
    /// Tokens of the texts (special tokens included, truncation applied).
    pub real_tokens: usize,
    /// Tokens the forward passes processed: each batch is `texts × longest`.
    pub padded_tokens: usize,
}

impl BatchStats {
    /// Share of processed tokens that were padding, 0 to 1.
    pub fn padding_ratio(&self) -> f64 {
        if self.padded_tokens == 0 {
            0.0
        } else {
            1.0 - self.real_tokens as f64 / self.padded_tokens as f64
        }
    }
}

/// One tokenised text waiting for a batch.
struct Encoded {
    index: usize,
    ids: Vec<u32>,
    types: Vec<u32>,
}

impl Embedder {
    /// Loads the model in `model_dir` (a directory with `manifest.json`).
    /// Reads only local files.
    pub fn load(model_dir: impl AsRef<Path>, options: Options) -> Result<Self> {
        let dir = model_dir.as_ref().to_path_buf();
        if options.intra_threads == 0 || options.inter_threads == 0 {
            return Err(Error::Invalid("thread counts must be at least 1".into()));
        }
        if !(0.0..=1.0).contains(&options.max_padding_waste) {
            return Err(Error::Invalid("max_padding_waste must be between 0 and 1".into()));
        }
        if options.batch_size == 0 {
            return Err(Error::Invalid("batch_size must be at least 1".into()));
        }
        let manifest = Manifest::read(&dir)?;
        if options.max_batch_tokens < manifest.model.max_tokens {
            return Err(Error::Invalid(format!(
                "max_batch_tokens {} is below the model's max_tokens {}",
                options.max_batch_tokens, manifest.model.max_tokens
            )));
        }
        let identity = manifest.identity(&dir, options.variant)?;
        let tok_path = verified_path(&dir, &manifest.tokenizer, options.verify_hashes)?;
        let model_path = verified_path(&dir, manifest.variant(&dir, options.variant)?, options.verify_hashes)?;

        let mut counter = Tokenizer::from_file(&tok_path).map_err(|e| Error::Tokenizer(e.to_string()))?;
        counter.with_padding(None);
        counter.with_truncation(None).map_err(|e| Error::Tokenizer(e.to_string()))?;
        let special_tokens =
            counter.get_post_processor().map(|p| tokenizers::PostProcessor::added_tokens(p, false)).unwrap_or(0);
        let mut encoder = counter.clone();
        encoder
            .with_truncation(Some(TruncationParams {
                max_length: manifest.model.max_tokens,
                strategy: TruncationStrategy::LongestFirst,
                stride: 0,
                direction: TruncationDirection::Right,
            }))
            .map_err(|e| Error::Tokenizer(e.to_string()))?;

        let session = build_session(&model_path, &options)?;
        let names: Vec<&str> = session.inputs().iter().map(|i| i.name()).collect();
        for need in ["input_ids", "attention_mask"] {
            if !names.contains(&need) {
                return Err(Error::Graph(format!("model has no {need} input (inputs: {names:?})")));
            }
        }
        if let Some(other) = names.iter().find(|n| !matches!(**n, "input_ids" | "attention_mask" | "token_type_ids")) {
            return Err(Error::Graph(format!("unexpected model input {other:?}")));
        }
        let has_token_types = names.contains(&"token_type_ids");
        let outputs: Vec<&str> = session.outputs().iter().map(|o| o.name()).collect();
        let output = if outputs.contains(&"last_hidden_state") {
            "last_hidden_state".to_string()
        } else if outputs.len() == 1 {
            outputs[0].to_string()
        } else {
            return Err(Error::Graph(format!("no last_hidden_state output (outputs: {outputs:?})")));
        };

        Ok(Embedder {
            dir,
            manifest,
            identity,
            options,
            encoder,
            counter,
            special_tokens,
            has_token_types,
            output,
            session: Mutex::new(session),
        })
    }

    /// How the model is used.
    pub fn descriptor(&self) -> &ModelDescriptor {
        &self.manifest.model
    }

    /// The manifest the model was loaded from.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The embedding-space identity the index stores (§6.3).
    pub fn identity(&self) -> &ModelIdentity {
        &self.identity
    }

    /// Output dimension.
    pub fn dims(&self) -> usize {
        self.manifest.model.dims
    }

    /// The options the model was loaded with.
    pub fn options(&self) -> &Options {
        &self.options
    }

    /// Loads the reducer shipped with the model for `dims` output
    /// dimensions, hash-checked like the model files.
    pub fn reducer(&self, dims: usize) -> Result<SeededProjection> {
        let entry = self.manifest.reducers.iter().find(|r| r.dims == dims).ok_or_else(|| {
            Error::manifest(self.dir.join(crate::model::MANIFEST_FILE), format!("no reducer to {dims} dimensions"))
        })?;
        let path = verified_path(&self.dir, &entry.file, self.options.verify_hashes)?;
        let p = SeededProjection::load(&path)?;
        if crate::quant::Reducer::input_dims(&p) != self.dims() || crate::quant::Reducer::output_dims(&p) != dims {
            return Err(Error::Invalid(format!("{}: shape does not match the manifest", path.display())));
        }
        Ok(p)
    }

    /// Tokens of `text` without special tokens and without truncation: what
    /// it costs against [`Embedder::document_token_budget`].
    pub fn count_tokens(&self, text: &str) -> Result<usize> {
        Ok(self.encode_plain(text)?.len())
    }

    /// Byte range in `text` of each token counted by
    /// [`Embedder::count_tokens`], in order. A chunker packs to the budget by
    /// cutting at a token's end. Ranges of consecutive tokens may share bytes
    /// (a character split into several pieces) and may skip whitespace.
    pub fn token_spans(&self, text: &str) -> Result<Vec<Range<usize>>> {
        Ok(self.encode_plain(text)?.get_offsets().iter().map(|&(s, e)| s..e).collect())
    }

    /// Tokens a passage can have before it is truncated: `max_tokens` minus
    /// the special tokens and the document prefix.
    pub fn document_token_budget(&self) -> Result<usize> {
        let prefix = self.count_tokens(&self.manifest.model.document_prefix)?;
        Ok(self.manifest.model.max_tokens.saturating_sub(self.special_tokens + prefix))
    }

    /// Embeds passages. Texts are tokenised (document prefix, truncation to
    /// `max_tokens`), sorted by length so each batch pads little, run in
    /// batches bounded by `batch_size` and `max_batch_tokens`, pooled and
    /// normalised. The result is in input order.
    pub fn embed_documents(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        Ok(self.embed_documents_with_stats(texts)?.0)
    }

    /// As [`Embedder::embed_documents`], also reporting the batching.
    pub fn embed_documents_with_stats(&self, texts: &[&str]) -> Result<(Vec<Vec<f32>>, BatchStats)> {
        let prefix = &self.manifest.model.document_prefix;
        self.embed_all(texts, prefix)
    }

    /// Embeds a question (with the query prefix).
    pub fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        let prefix = &self.manifest.model.query_prefix;
        let (mut v, _) = self.embed_all(&[text], prefix)?;
        v.pop().ok_or_else(|| Error::Runtime("no output for the query".into()))
    }

    fn encode_plain(&self, text: &str) -> Result<tokenizers::Encoding> {
        self.counter.encode(text, false).map_err(|e| Error::Tokenizer(e.to_string()))
    }

    fn embed_all(&self, texts: &[&str], prefix: &str) -> Result<(Vec<Vec<f32>>, BatchStats)> {
        // Tokenise one text at a time: the tokenizers crate's batch API runs
        // on a global rayon pool sized by the core count, which the thread
        // budget forbids.
        let mut encoded = Vec::with_capacity(texts.len());
        for (index, text) in texts.iter().enumerate() {
            let input: Cow<'_, str> =
                if prefix.is_empty() { Cow::Borrowed(text) } else { Cow::Owned(format!("{prefix}{text}")) };
            let enc = self.encoder.encode(input.as_ref(), true).map_err(|e| Error::Tokenizer(e.to_string()))?;
            encoded.push(Encoded { index, ids: enc.get_ids().to_vec(), types: enc.get_type_ids().to_vec() });
        }
        // Longest first: the first batch is the largest, so a batch that
        // does not fit in memory fails early.
        encoded.sort_by(|a, b| b.ids.len().cmp(&a.ids.len()).then(a.index.cmp(&b.index)));

        let mut out: Vec<Vec<f32>> = vec![Vec::new(); texts.len()];
        let mut stats = BatchStats::default();
        let mut start = 0;
        while start < encoded.len() {
            let longest = encoded[start].ids.len().max(1);
            let by_tokens = (self.options.max_batch_tokens / longest).max(1);
            let cap = encoded.len().min(start + self.options.batch_size.min(by_tokens));
            // Sorted longest first, so the batch is padded to its first text;
            // close it before a text that would waste too much.
            let mut end = start + 1;
            let mut real = longest.min(encoded[start].ids.len().max(1));
            while end < cap {
                let next = encoded[end].ids.len().max(1);
                let padded = (end + 1 - start) * longest;
                if 1.0 - (real + next) as f64 / padded as f64 > f64::from(self.options.max_padding_waste) {
                    break;
                }
                real += next;
                end += 1;
            }
            let batch = &encoded[start..end];
            let vectors = self.run_batch(batch, longest)?;
            stats.batches += 1;
            stats.real_tokens += batch.iter().map(|e| e.ids.len()).sum::<usize>();
            stats.padded_tokens += batch.len() * longest;
            for (e, v) in batch.iter().zip(vectors) {
                out[e.index] = v;
            }
            start = end;
        }
        Ok((out, stats))
    }

    fn run_batch(&self, batch: &[Encoded], len: usize) -> Result<Vec<Vec<f32>>> {
        let n = batch.len();
        let mut ids = vec![0i64; n * len];
        let mut mask = vec![0i64; n * len];
        let mut types = vec![0i64; n * len];
        for (r, e) in batch.iter().enumerate() {
            for (c, (&id, &ty)) in e.ids.iter().zip(&e.types).enumerate() {
                ids[r * len + c] = id as i64;
                mask[r * len + c] = 1;
                types[r * len + c] = ty as i64;
            }
        }
        let shape = [n as i64, len as i64];
        let mut inputs: Vec<(Cow<'_, str>, SessionInputValue<'_>)> = vec![
            ("input_ids".into(), Tensor::from_array((shape, ids))?.into()),
            ("attention_mask".into(), Tensor::from_array((shape, mask.clone()))?.into()),
        ];
        if self.has_token_types {
            inputs.push(("token_type_ids".into(), Tensor::from_array((shape, types))?.into()));
        }

        let mut session = self.session.lock().map_err(|_| Error::Runtime("session lock poisoned by a panic".into()))?;
        let outputs = session.run(inputs)?;
        let value = outputs.get(&self.output).ok_or_else(|| Error::Graph(format!("output {} missing", self.output)))?;
        let (out_shape, data) = value.try_extract_tensor::<f32>()?;
        let dims = self.manifest.model.dims;
        if out_shape.len() != 3 || out_shape[0] != n as i64 || out_shape[1] != len as i64 || out_shape[2] != dims as i64
        {
            return Err(Error::Graph(format!("output shape {:?}, expected [{n}, {len}, {dims}]", &out_shape[..])));
        }

        let mut result = Vec::with_capacity(n);
        for r in 0..n {
            let rows = &data[r * len * dims..(r + 1) * len * dims];
            let mut v = match self.manifest.model.pooling {
                Pooling::Cls => rows[..dims].to_vec(),
                Pooling::Mean => {
                    let mut acc = vec![0.0f32; dims];
                    let mut count = 0usize;
                    for t in 0..len {
                        if mask[r * len + t] == 1 {
                            count += 1;
                            for (a, x) in acc.iter_mut().zip(&rows[t * dims..(t + 1) * dims]) {
                                *a += x;
                            }
                        }
                    }
                    let k = 1.0 / count.max(1) as f32;
                    acc.iter_mut().for_each(|a| *a *= k);
                    acc
                }
            };
            if self.manifest.model.normalize {
                // As torch.nn.functional.normalize: divide by max(norm, 1e-12).
                let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
                v.iter_mut().for_each(|x| *x /= norm);
            }
            result.push(v);
        }
        Ok(result)
    }
}

/// The process's one ONNX Runtime environment. ONNX Runtime allows one per
/// process and `ort` cannot recreate it once dropped, so it is created on
/// first use and kept for the life of the process. It has no global thread
/// pool: every session has its own, sized by [`Options`].
///
/// No telemetry (§10: nothing leaves the device). pyke's builds have it off
/// already; this also covers a Microsoft build linked from source. A host
/// process that creates its own `ort` environment first makes this fail.
fn environment() -> Result<&'static ort::environment::Environment> {
    static ENV: OnceLock<std::result::Result<ort::environment::Environment, String>> = OnceLock::new();
    ENV.get_or_init(|| ort::init().with_name("swarm-embed").with_telemetry(false).build().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| Error::Runtime(e.clone()))
}

fn build_session(model: &Path, o: &Options) -> Result<Session> {
    let session = Session::builder(environment()?)?
        .with_optimization_level(GraphOptimizationLevel::Level3)?
        .with_intra_threads(o.intra_threads)?
        .with_inter_threads(o.inter_threads)?
        .with_parallel_execution(o.inter_threads > 1)?
        .with_intra_op_spinning(o.spin)?
        .with_inter_op_spinning(o.spin)?
        .commit_from_file(model)?;
    Ok(session)
}
