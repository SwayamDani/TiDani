//! The relevance floor (RFC 0002 §7, principle 6 "refuse before guessing").
//!
//! Every candidate gets a probability of being relevant from a logistic
//! model over signals that are available without reading its text:
//!
//! | Feature | Meaning |
//! |---|---|
//! | `keyword` | BM25 score / idf mass of the question (all its terms, at `tf = 1`). About the share of the question's information the chunk holds, times BM25's length factor |
//! | `coverage` | Share of the question's idf mass (its 16 rarest terms) that occurs anywhere the caller can see. Nonsense words and other corpora's names have none |
//! | `dense_cos` | Cosine of the question against the chunk's sign-bit code |
//! | `dense_z` | That cosine standardised against the dense lane's own candidate list for this question (`(cos - mean) / std` over the top `dense` depth): how much this hit stands out from what the model finds for any text |
//! | `both` | The candidate is in the top 10 of both the keyword and the dense lane |
//! | `exact` | The exact lane matched it (identifier or phrase) |
//!
//! A question's confidence is its best candidate's probability; below
//! [`Calibration::floor`] the node answers `no_match`. Two weight sets are
//! kept: `full` (all features; valid only for the embedding model named in
//! `model`) and `keyword_only` (keyword, coverage, exact), used when the
//! dense lane did not run, was dropped, or runs another model. The README
//! says what the shipped weights were fitted on and how to refit them.

use serde::Serialize;

/// Number of features.
pub const N_FEATURES: usize = 6;

/// Which features the full model is fitted on. `exact` is not learned: the
/// public judged sets have almost no identifier questions, so an exact match
/// is a rule instead (its probability is raised to the floor, see
/// [`crate::Retriever::rank`]).
pub const FULL_MASK: [bool; N_FEATURES] = [true, true, true, true, true, false];

/// Which features the keyword-only model is fitted on.
pub const KEYWORD_ONLY_MASK: [bool; N_FEATURES] = [true, true, false, false, false, false];

/// A candidate's signals. See the module table.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct Features {
    /// BM25 / idf mass of the question.
    pub keyword: f32,
    /// Visible share of the rarest terms' idf.
    pub coverage: f32,
    /// Cosine against the sign-bit code.
    pub dense_cos: f32,
    /// That cosine standardised over the dense lane's list.
    pub dense_z: f32,
    /// 1 when in the top `agree` of both lanes.
    pub both: f32,
    /// 1 when matched by the exact lane.
    pub exact: f32,
}

impl Features {
    /// In weight order.
    pub fn to_array(&self) -> [f32; N_FEATURES] {
        [self.keyword, self.coverage, self.dense_cos, self.dense_z, self.both, self.exact]
    }
}

/// Logistic weights over [`Features::to_array`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Weights {
    /// Intercept.
    pub bias: f32,
    /// One weight per feature, in [`Features::to_array`] order.
    pub w: [f32; N_FEATURES],
}

impl Weights {
    /// Probability of relevance.
    pub fn probability(&self, f: &Features) -> f32 {
        let x = f.to_array();
        let z = self.bias + self.w.iter().zip(x).map(|(w, x)| w * x).sum::<f32>();
        1.0 / (1.0 + (-z).exp())
    }
}

/// Number of question-level ("topic") features.
pub const N_TOPIC: usize = 5;

/// What a question looks like to the node as a whole, for the three-state
/// decision: is *anything* here on its topic? Computed once per question
/// from the ranking, without reading text.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct TopicFeatures {
    /// `ln(c / (1 - c))` of the question's confidence (best candidate's
    /// probability, exact rule applied), clipped to ±[`LOGIT_CLIP`].
    pub confidence_logit: f32,
    /// Best cosine in the dense lane (0 without one).
    pub dense_cos: f32,
    /// Best `keyword` feature over the candidates.
    pub keyword: f32,
    /// [`Features::coverage`] (the same for every candidate).
    pub coverage: f32,
    /// Share of the question's names (capitalised words after the first)
    /// whose terms are all absent at the caller's level; 0 when it names
    /// nothing. A question about something this node has never seen.
    pub names_absent: f32,
}

/// Clip for [`TopicFeatures::confidence_logit`] (probability 1e-4).
pub const LOGIT_CLIP: f32 = 9.21;

impl TopicFeatures {
    /// In weight order.
    pub fn to_array(&self) -> [f32; N_TOPIC] {
        [self.confidence_logit, self.dense_cos, self.keyword, self.coverage, self.names_absent]
    }

    /// The clipped logit of a probability.
    pub fn logit(p: f32) -> f32 {
        let p = p.clamp(1e-4, 1.0 - 1e-4);
        (p / (1.0 - p)).ln().clamp(-LOGIT_CLIP, LOGIT_CLIP)
    }
}

/// A linear score over [`TopicFeatures`] and the threshold below which the
/// node answers `no_match`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Topic {
    /// Intercept.
    pub bias: f32,
    /// One weight per feature, in [`TopicFeatures::to_array`] order.
    pub w: [f32; N_TOPIC],
    /// Score below which nothing here is on the question's topic.
    pub no_match_below: f32,
}

impl Topic {
    /// The question's topic score (a logit; higher is more on topic).
    pub fn score(&self, f: &TopicFeatures) -> f32 {
        self.bias + self.w.iter().zip(f.to_array()).map(|(w, x)| w * x).sum::<f32>()
    }
}

/// The three-state answer of the floor (README, "Relevance floor").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchState {
    /// Some candidate is a match: probability at or above the floor, an
    /// exact match, or a dense cosine at or above `dense_match`.
    Match,
    /// Nothing is a match, but the question is on a topic this node holds:
    /// results are returned, flagged, for the cloud's reranker to judge.
    Weak,
    /// Nothing here is on the question's topic: no results.
    NoMatch,
}

/// A fitted floor: weights, thresholds, and what they are valid for.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Calibration {
    /// Embedding model identity the dense features were fitted with
    /// ([`crate::QueryEmbedder::identity`]). `None`: no dense weights.
    pub model: Option<String>,
    /// Tokenizer version the keyword features were fitted with.
    pub tokenizer: String,
    /// Weights over every feature (needs `model`).
    pub full: Weights,
    /// Weights without the dense features.
    pub keyword_only: Weights,
    /// Confidence at or above which a question is answered (full model).
    pub floor: f32,
    /// The same for the keyword-only model.
    pub floor_keyword_only: f32,
    /// A candidate whose dense cosine is at least this is a match on its
    /// own (full model only): strong dense evidence clears the floor even
    /// when the keyword features are weak (paraphrases).
    pub dense_match: f32,
    /// `no_match` decision when the full model scored the question.
    pub topic_full: Topic,
    /// `no_match` decision for the keyword-only model.
    pub topic_keyword_only: Topic,
    /// Where the numbers come from.
    pub provenance: String,
}

/// Which weight set scored a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FloorModel {
    /// All features; the dense lane ran with the calibrated model.
    Full,
    /// Keyword features only.
    KeywordOnly,
}

impl Calibration {
    /// The shipped calibration: `bge-small-en-v1.5` int8 (the embed crate's
    /// model directory), tokenizer version 2, fitted by `retrieve-bench
    /// eval` on the BEIR SciFact train split against off-domain and
    /// nonsense questions. See README, "Relevance floor", for the data, the
    /// held-out numbers and the refit procedure.
    pub fn shipped() -> Calibration {
        Calibration {
            model: Some(SHIPPED_MODEL.to_string()),
            tokenizer: format!("swarm-tokenizer/{}", swarm_tokenizer::TOKENIZER_VERSION),
            full: SHIPPED_FULL,
            keyword_only: SHIPPED_KEYWORD,
            floor: SHIPPED_FLOOR,
            floor_keyword_only: SHIPPED_FLOOR_KEYWORD,
            dense_match: SHIPPED_DENSE_MATCH,
            topic_full: SHIPPED_TOPIC_FULL,
            topic_keyword_only: SHIPPED_TOPIC_KEYWORD,
            provenance: SHIPPED_PROVENANCE.to_string(),
        }
    }

    /// The `no_match` decision for a weight set.
    pub fn topic(&self, m: FloorModel) -> &Topic {
        match m {
            FloorModel::Full => &self.topic_full,
            FloorModel::KeywordOnly => &self.topic_keyword_only,
        }
    }

    /// The three-state decision for a question: `any_strong` says whether
    /// some candidate is a match (probability at or above the floor, an
    /// exact match, or dense cosine at or above `dense_match`).
    pub fn state(&self, m: FloorModel, any_strong: bool, topic: &TopicFeatures) -> MatchState {
        if any_strong {
            MatchState::Match
        } else if self.topic(m).score(topic) < self.topic(m).no_match_below {
            MatchState::NoMatch
        } else {
            MatchState::Weak
        }
    }

    /// The weights and floor to use, given the embedder identity of a
    /// request whose dense lane produced results (`None` otherwise).
    pub fn select(&self, dense_model: Option<&str>) -> (FloorModel, &Weights, f32) {
        match (dense_model, self.model.as_deref()) {
            (Some(a), Some(b)) if a == b => (FloorModel::Full, &self.full, self.floor),
            _ => (FloorModel::KeywordOnly, &self.keyword_only, self.floor_keyword_only),
        }
    }
}

/// Model identity the shipped full weights belong to.
pub const SHIPPED_MODEL: &str = "BAAI/bge-small-en-v1.5@5c38ec7c405ec4b44b94cc5a9bb96e735b38267a/int8/sha256:a15a2dcca7f6b7dab82f1d79739ffb4a45ea4e06a742b5a1f39e1ac64baa3aca/cfg:3160c56d4de094a6";

// Fitted by `retrieve-bench eval` (README, "Relevance floor").
const SHIPPED_FULL: Weights =
    Weights { bias: -6.955_165, w: [5.511_602, -0.576_322, 10.203_983, 0.556_158, 0.761_149, 0.0] };
const SHIPPED_KEYWORD: Weights = Weights { bias: -2.964_43, w: [8.781_912, 0.095_296, 0.0, 0.0, 0.0, 0.0] };
const SHIPPED_FLOOR: f32 = 0.723_805_5;
const SHIPPED_FLOOR_KEYWORD: f32 = 0.656_844_5;
// Fitted offline on 2026-11-16: the eval corpus's answerable questions against its
// out-of-domain questions, threshold at the 1% quantile of the answerable
// scores; `dense_match` the smallest cosine above every wrong chunk of an
// answerable question. Method in the README.
const SHIPPED_DENSE_MATCH: f32 = 0.52;
const SHIPPED_TOPIC_FULL: Topic =
    Topic { bias: -3.05386, w: [0.18851, 8.00842, 2.54284, 3.06359, -3.71339], no_match_below: -2.90044 };
const SHIPPED_TOPIC_KEYWORD: Topic =
    Topic { bias: -0.0691552, w: [0.277975, 0.0, 2.14406, 3.06188, -4.10284], no_match_below: -3.00823 };
const SHIPPED_PROVENANCE: &str = "retrieve-bench eval 2026-11-15: BEIR SciFact train (809 questions, \
     top 30 candidates each) against FiQA and pseudo-word questions (calibration halves); \
     floor at the best balanced accuracy";

/// Fits logistic weights by full-batch gradient descent on standardised
/// features with L2 penalty `l2`. Features where `mask` is false get weight
/// 0. Deterministic. Positives are weighted so both classes count equally.
pub fn fit_logistic(xs: &[[f32; N_FEATURES]], ys: &[bool], mask: [bool; N_FEATURES], iters: usize, l2: f64) -> Weights {
    let n = xs.len().min(ys.len());
    if n == 0 {
        return Weights { bias: 0.0, w: [0.0; N_FEATURES] };
    }
    let mut mean = [0f64; N_FEATURES];
    let mut sd = [0f64; N_FEATURES];
    for x in &xs[..n] {
        for j in 0..N_FEATURES {
            mean[j] += x[j] as f64;
        }
    }
    for m in &mut mean {
        *m /= n as f64;
    }
    for x in &xs[..n] {
        for j in 0..N_FEATURES {
            sd[j] += (x[j] as f64 - mean[j]).powi(2);
        }
    }
    for s in &mut sd {
        *s = (*s / n as f64).sqrt().max(1e-9);
    }
    let pos = ys[..n].iter().filter(|&&y| y).count().max(1) as f64;
    let neg = (n as f64 - pos).max(1.0);
    let (wp, wn) = (n as f64 / (2.0 * pos), n as f64 / (2.0 * neg));
    let mut w = [0f64; N_FEATURES];
    let mut b = 0f64;
    let lr = 0.5;
    for _ in 0..iters {
        let mut gw = [0f64; N_FEATURES];
        let mut gb = 0f64;
        for (x, &y) in xs[..n].iter().zip(&ys[..n]) {
            let mut z = b;
            for j in 0..N_FEATURES {
                if mask[j] {
                    z += w[j] * (x[j] as f64 - mean[j]) / sd[j];
                }
            }
            let p = 1.0 / (1.0 + (-z).exp());
            let (t, cw) = if y { (1.0, wp) } else { (0.0, wn) };
            let g = cw * (p - t);
            gb += g;
            for j in 0..N_FEATURES {
                if mask[j] {
                    gw[j] += g * (x[j] as f64 - mean[j]) / sd[j];
                }
            }
        }
        b -= lr * gb / n as f64;
        for j in 0..N_FEATURES {
            if mask[j] {
                w[j] -= lr * (gw[j] / n as f64 + l2 * w[j]);
            }
        }
    }
    // Back to raw feature units.
    let mut out = Weights { bias: b as f32, w: [0.0; N_FEATURES] };
    let mut bias = b;
    for j in 0..N_FEATURES {
        if mask[j] {
            out.w[j] = (w[j] / sd[j]) as f32;
            bias -= w[j] * mean[j] / sd[j];
        }
    }
    out.bias = bias as f32;
    out
}

/// The threshold on question confidence that maximises balanced accuracy
/// (refusal recall + answer recall) between questions that have an answer
/// in the index and questions that do not. Independent of the class mix.
pub fn choose_floor(answerable: &[f32], unanswerable: &[f32]) -> f32 {
    let mut cuts: Vec<f32> = answerable.iter().chain(unanswerable).copied().collect();
    cuts.sort_by(|a, b| a.total_cmp(b));
    cuts.dedup();
    let mut best = (f64::NEG_INFINITY, 0.5f32);
    for &c in &cuts {
        let tpr = answerable.iter().filter(|&&a| a >= c).count() as f64 / answerable.len().max(1) as f64;
        let tnr = unanswerable.iter().filter(|&&u| u < c).count() as f64 / unanswerable.len().max(1) as f64;
        let s = tpr + tnr;
        if s > best.0 {
            best = (s, c);
        }
    }
    best.1
}

/// Refusal precision and recall at `floor`: of the refused questions, the
/// share that had no answer; of the questions with no answer, the share
/// refused.
pub fn refusal_pr(answerable: &[f32], unanswerable: &[f32], floor: f32) -> (f64, f64) {
    let refused_bad = unanswerable.iter().filter(|&&u| u < floor).count();
    let refused_good = answerable.iter().filter(|&&a| a < floor).count();
    let refused = refused_bad + refused_good;
    let p = if refused == 0 { f64::NAN } else { refused_bad as f64 / refused as f64 };
    let r = refused_bad as f64 / unanswerable.len().max(1) as f64;
    (p, r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_separates_a_simple_signal() {
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        for i in 0..200 {
            let v = i as f32 / 200.0;
            xs.push([v, 0.0, 0.0, 0.0, 0.0, 0.0]);
            ys.push(v > 0.6);
        }
        let w = fit_logistic(&xs, &ys, [true; N_FEATURES], 2000, 1e-4);
        let f = |k| Features { keyword: k, ..Default::default() };
        assert!(w.probability(&f(0.9)) > 0.8);
        assert!(w.probability(&f(0.2)) < 0.2);
        assert!(w.w[1] == 0.0 || w.w[1].abs() < 1e-6);
    }

    #[test]
    fn mask_keeps_weights_at_zero() {
        let xs = vec![[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], [0.0; 6]];
        let ys = vec![true, false];
        let w = fit_logistic(&xs, &ys, KEYWORD_ONLY_MASK, 100, 0.0);
        assert_eq!(w.w[2], 0.0);
        assert_eq!(w.w[3], 0.0);
        assert_eq!(w.w[4], 0.0);
    }

    #[test]
    fn floor_between_classes() {
        let a = [0.9, 0.8, 0.7];
        let u = [0.1, 0.2, 0.3];
        let f = choose_floor(&a, &u);
        assert!(f > 0.3 && f <= 0.7);
        assert_eq!(refusal_pr(&a, &u, f), (1.0, 1.0));
    }

    #[test]
    fn shipped_weights_refuse_nothing_and_accept_strong_evidence() {
        let c = Calibration::shipped();
        // Nothing visible, dense score typical of an unrelated question.
        let none = Features { dense_cos: 0.3, ..Default::default() };
        assert!(c.full.probability(&none) < c.floor);
        assert!(c.keyword_only.probability(&none) < c.floor_keyword_only);
        // Most of the question's idf in the chunk, close in the dense space,
        // top of both lanes.
        let strong = Features { keyword: 0.8, coverage: 1.0, dense_cos: 0.75, dense_z: 3.0, both: 1.0, exact: 0.0 };
        assert!(c.full.probability(&strong) > c.floor);
        assert!(c.keyword_only.probability(&strong) > c.floor_keyword_only);
        assert_ne!(c.provenance, "not fitted");
    }

    #[test]
    fn state_is_match_weak_or_no_match() {
        let mut c = Calibration::shipped();
        c.topic_full = Topic { bias: 0.0, w: [1.0, 0.0, 0.0, 0.0, -3.0], no_match_below: -1.0 };
        let on_topic = TopicFeatures::default();
        let unknown_name = TopicFeatures { names_absent: 1.0, ..on_topic };
        assert_eq!(c.state(FloorModel::Full, true, &unknown_name), MatchState::Match);
        assert_eq!(c.state(FloorModel::Full, false, &on_topic), MatchState::Weak);
        assert_eq!(c.state(FloorModel::Full, false, &unknown_name), MatchState::NoMatch);
        assert!(TopicFeatures::logit(0.5).abs() < 1e-6);
        assert_eq!(TopicFeatures::logit(0.0), -LOGIT_CLIP);
        assert_eq!(TopicFeatures::logit(1.0), LOGIT_CLIP);
    }

    #[test]
    fn shipped_topic_refuses_unknown_names_and_keeps_paraphrases() {
        let c = Calibration::shipped();
        // Out of domain: low confidence, the dense lane's best is unremarkable,
        // nothing of the question visible, its name unknown.
        let ood = TopicFeatures {
            confidence_logit: TopicFeatures::logit(0.2),
            dense_cos: 0.31,
            keyword: 0.1,
            coverage: 0.0,
            names_absent: 1.0,
        };
        // A paraphrase: low confidence too, but some of its words and a
        // closer dense neighbour are here, and it names nothing unknown.
        let paraphrase = TopicFeatures {
            confidence_logit: TopicFeatures::logit(0.2),
            dense_cos: 0.36,
            keyword: 0.3,
            coverage: 0.4,
            names_absent: 0.0,
        };
        for m in [FloorModel::Full, FloorModel::KeywordOnly] {
            assert_eq!(c.state(m, false, &ood), MatchState::NoMatch, "{m:?}");
            assert_eq!(c.state(m, false, &paraphrase), MatchState::Weak, "{m:?}");
        }
    }

    #[test]
    fn select_falls_back_to_keyword_only_on_model_mismatch() {
        let c = Calibration::shipped();
        assert_eq!(c.select(Some("other")).0, FloorModel::KeywordOnly);
        assert_eq!(c.select(None).0, FloorModel::KeywordOnly);
        assert_eq!(c.select(Some(SHIPPED_MODEL)).0, FloorModel::Full);
    }
}
