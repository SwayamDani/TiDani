// Fidelity check for the lab's Bloom filters: the filters bloom-export built (the node's crate) are read by the cloud's
// own code path (wasm tokenizer: gateTerms, filterKey, contains) and must agree, per question, with what the exporter
// reported. Run (after `bloom-export ... --terms gate --dump-filters 12 c6-check.json`):
//   node --no-warnings bloom_check.ts c6-check.json c6-questions.jsonl
import { readFileSync } from "node:fs";
import { loadTokenizer } from "../../cloud/packages/tokenizer/src/index.ts";

const [dumpPath, questionsPath] = process.argv.slice(2) as [string, string];
const out = JSON.parse(readFileSync(dumpPath, "utf-8")) as {
  filter: { mode: string; fpr_mean: number };
  questions: { gate: string[]; terms: { t: string; m: number; n: number[] }[] }[];
  dump: { routing_key: string; lo: string; hi: string; filters: string[] };
};
const questions = readFileSync(questionsPath, "utf-8").trim().split("\n").map((l) => JSON.parse(l) as string);
const unb64 = (s: string) => new Uint8Array(Buffer.from(s.replace(/-/g, "+").replace(/_/g, "/"), "base64"));
const wasm = new WebAssembly.Module(readFileSync(new URL("../../cloud/packages/tokenizer/wasm/swarm_tokenizer_bg.wasm", import.meta.url)));
const tok = loadTokenizer(wasm);
const key = tok.filterKey(unb64(out.dump.routing_key), "terms", out.dump.lo, out.dump.hi);
const filters = out.dump.filters.map(unb64);

let gateMismatch = 0, listed = 0, listMismatch = 0, countMismatch = 0, probes = 0, gateTerms = 0;
questions.forEach((q, i) => {
  const row = out.questions[i];
  if (row === undefined) return;
  const cloudGate = tok.gateTerms(q);
  gateTerms += cloudGate.length;
  if (JSON.stringify(cloudGate) !== JSON.stringify(row.gate)) gateMismatch++;
  for (const term of row.terms) {
    // Only gate terms are comparable here (the cloud probes gate terms); a "words" export has others.
    if (!cloudGate.includes(term.t)) continue;
    const cloud = filters.map((f, n) => (tok.contains(f, key, term.t) ? n : -1)).filter((n) => n >= 0);
    probes++;
    if (cloud.length !== term.m) countMismatch++;
    if (term.n.length > 0) {
      listed++;
      if (JSON.stringify(cloud) !== JSON.stringify(term.n)) listMismatch++;
    }
  }
});
console.log(JSON.stringify({ questions: questions.length, gateTerms, gateMismatch, probes, listed, listMismatch, countMismatch, rustFprMean: out.filter.fpr_mean }));
if (gateMismatch + listMismatch + countMismatch > 0) process.exit(1);
