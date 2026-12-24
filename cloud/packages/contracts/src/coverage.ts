// Coverage cues: phrasings that ask for *everything* in the person's documents (a cheat sheet,
// every topic, a study guide). Dependency-free, shared by the query pipeline (which makes such a
// question broad) and the control worker (which gives it the long deadline before the pipeline runs).

//
// A question that asks for *everything* in the documents is broad, whatever the small rewrite
// model labelled it: code, not the model, decides. Each row is one group of phrasings; a
// narrow question that merely contains "all" or "every" ("every member listed in the Q3
// footnote", "all new hires") matches none of them, because each cue names a whole (topics,
// chapters, a document, the course), not a quantifier on some entity.
const NOUNS = "(?:topics?|lectures?|chapters?|sections?|documents?|docs?|files?|modules?|units?|slides?|notes|readings?)";
export const COVERAGE_CUES: readonly (readonly [group: string, pattern: RegExp])[] = [
  // "each and every topic", "each & every one"
  ["each and every", /\beach\s*(?:and|&|n|an)\s*every\b/i],
  // "every topic", "every lecture/chapter/section/document", "all topics", "all the chapters"
  ["every/all + a whole", new RegExp(`\\bevery\\s+${NOUNS}\\b|\\ball\\s+(?:of\\s+)?(?:the\\s+|my\\s+|our\\s+)?${NOUNS}\\b`, "i")],
  // "everything about/in/we/that/covered ..." ("every thing" too)
  ["everything", /\bevery\s?thing\s+(?:about|in|we|that|from|covered|discussed|taught|mentioned|on)\b/i],
  // study material: "cheat sheet", "study guide", "revision notes", "tl;dr"
  ["study material", /\bch(?:ea|ae)t[\s-]*sh?ee?t\b|\bcheatsheet\b|\bstudy[\s-]*guide\b|\brevis(?:ion|e)[\s-]*(?:notes|sheet|guide)\b|\btl;?\s?dr\b/i],
  // "summary of all/everything/the whole/my ...", "summarize all ..."
  ["summaries", /\bsummar(?:y|ie?s|i[sz]e|i[sz]ing)\s+(?:of\s+)?(?:all|everything|the\s+whole|the\s+entire|my)\b/i],
  // "overview of", "walk me through"
  ["overviews", /\boverview\s+of\b|\bwalk\s+me\s+through\b/i],
  // "from all my ...", "across all ..."
  ["across everything", /\bfrom\s+all\s+(?:my|the|of)\b|\bacross\s+(?:all|every)\b/i],
  // "each lecture/topic/chapter/document/file"
  ["each + a part", new RegExp(`\\beach\\s+(?:lecture|topic|chapter|section|document|file|class|module|unit|week|slide)s?\\b`, "i")],
  // "the whole course/contract/document/folder"
  ["the whole", /\bthe\s+(?:whole|entire|full)\s+(?:course|contract|document|folder|class|semester|handbook|book)\b/i],
];

/** How much of the end of a long prompt is the question; a cue in pasted material above it counts for nothing. */
export const COVERAGE_TAIL_CHARS = 300;
/** A prompt up to this long is judged whole. */
export const COVERAGE_WHOLE_CHARS = 1_000;

/** The cue group that makes `question` a coverage question, or null. A long prompt is judged by its last COVERAGE_TAIL_CHARS. */
export function coverageCueOf(question: string): string | null {
  const text = question.length <= COVERAGE_WHOLE_CHARS ? question : question.trim().slice(-COVERAGE_TAIL_CHARS);
  return COVERAGE_CUES.find(([, pattern]) => pattern.test(text))?.[0] ?? null;
}
