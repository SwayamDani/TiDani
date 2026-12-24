//! The exact lane: identifier-like terms and quoted phrases.
//!
//! - **Identifiers.** Chunks holding every identifier-like question term
//!   (`MatchMode::All`). If none holds all of them, chunks holding each one.
//!   A term (or set) that matches more than `depths.exact` visible chunks is
//!   not selective and adds nothing: the tier is for "the one file that says
//!   `INV-2029-00418`", not for a word that happens to look like code.
//! - **Phrases.** `Reader::phrase_search`: the index finds chunks with all
//!   the words, then each candidate's text is read, verified against the
//!   index and checked for the words in sequence (§3.2). In probe mode no
//!   text is read: chunks with all the words count, unverified.

use crate::fusion::ExactKind;
use crate::lanes::{ExactOut, LaneInputs};
use index::{ChunkLocation, Index, MatchMode, QueryTerm, SourceReader};
use std::collections::{BTreeMap, HashMap};

/// Longest term the index keeps (`index::tokenize::MAX_TERM_BYTES`); longer
/// identifiers were never indexed and cannot match.
const INDEX_MAX_TERM_BYTES: usize = 64;

fn add(m: &mut BTreeMap<i64, (i64, ExactKind)>, hits: &[index::KeywordHit], kind: ExactKind) {
    for h in hits {
        let e = m.entry(h.text_id).or_insert((h.chunk_id, kind));
        e.1 = e.1.max(kind);
    }
}

pub(crate) fn exact_lane(idx: &Index, src: &dyn SourceReader, inp: &LaneInputs) -> index::Result<ExactOut> {
    let r = idx.reader()?;
    let max = inp.depths.exact;
    let lvl = inp.max_level;
    let mut m = BTreeMap::new();

    let ids: Vec<QueryTerm> = inp
        .parsed
        .identifiers
        .iter()
        .filter(|t| t.len() <= INDEX_MAX_TERM_BYTES)
        .map(|t| QueryTerm { term: t.clone(), prefix: false })
        .collect();
    if !ids.is_empty() {
        let all = r.search_terms(&ids, MatchMode::All, lvl, max + 1)?;
        if !all.is_empty() {
            if all.len() <= max {
                add(&mut m, &all, ExactKind::Identifier);
            }
        } else if ids.len() > 1 {
            for id in &ids {
                let hits = r.search_terms(std::slice::from_ref(id), MatchMode::All, lvl, max + 1)?;
                if hits.len() <= max {
                    add(&mut m, &hits, ExactKind::Identifier);
                }
            }
        }
    }

    let mut docs: HashMap<index::FileId, Option<String>> = HashMap::new();
    for p in &inp.parsed.phrases {
        if inp.verify_phrases {
            let mut fetch = |loc: &ChunkLocation| -> Option<String> {
                if loc.stored_text {
                    let doc = docs.entry(loc.file_id).or_insert_with(|| r.stored_text(loc.file_id).ok().flatten());
                    doc.as_deref().and_then(|t| t.get(loc.start..loc.end)).map(str::to_owned)
                } else {
                    src.read_range(&loc.source_root, &loc.rel_path, loc.start, loc.end)
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                }
            };
            let res = r.phrase_search(p, lvl, max, inp.depths.phrase_candidates, &mut fetch)?;
            add(&mut m, &res.hits, ExactKind::Phrase);
        } else {
            let words = r.query_terms(p);
            // Unverified (probe) phrases rest on the index alone, which stores no stop words. A phrase made only of
            // them could sit in any chunk, so it gives no exact signal here, by the same rule as a phrase whose
            // words are in more than `max` chunks. Narrowing it would mean reading text, which a probe never does;
            // the verified path scans for it instead (`phrase_search`).
            if words.iter().all(|w| index::keyword::stop::is_stop_term(&w.term)) {
                continue;
            }
            let hits = r.search_terms(&words, MatchMode::All, lvl, max + 1)?;
            if hits.len() <= max {
                add(&mut m, &hits, ExactKind::Phrase);
            }
        }
    }
    Ok(ExactOut { matches: m })
}
