//! The embedding seam: what the retriever needs from a model.
//!
//! Behind a trait so tests run without a model and the bench can serve
//! cached query vectors. [`embed::Embedder`] implements it with the `embed`
//! feature.

/// A query-side embedder in the index's embedding space.
pub trait QueryEmbedder: Send + Sync {
    /// The model identity. The dense part of a [`crate::Calibration`] is
    /// used only when this equals the calibration's `model`; cosine
    /// distributions are a property of the model.
    fn identity(&self) -> String;
    /// Dimension of the vectors.
    fn dims(&self) -> usize;
    /// The question's vector (L2-normalised, query prefix applied).
    fn embed_query(&self, text: &str) -> std::result::Result<Vec<f32>, String>;
    /// Document-side vectors for candidate passages, one per input, in
    /// order (used by dense passage selection).
    fn embed_passages(&self, texts: &[&str]) -> std::result::Result<Vec<Vec<f32>>, String>;
}

#[cfg(feature = "embed")]
impl QueryEmbedder for embed::Embedder {
    fn identity(&self) -> String {
        embed::Embedder::identity(self).to_string()
    }
    fn dims(&self) -> usize {
        embed::Embedder::dims(self)
    }
    fn embed_query(&self, text: &str) -> std::result::Result<Vec<f32>, String> {
        embed::Embedder::embed_query(self, text).map_err(|e| e.to_string())
    }
    fn embed_passages(&self, texts: &[&str]) -> std::result::Result<Vec<Vec<f32>>, String> {
        self.embed_documents(texts).map_err(|e| e.to_string())
    }
}
