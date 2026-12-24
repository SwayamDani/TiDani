"""build_corpus.py [chunks-per-node]: each node's documents and the answer key.

LoTTE's topic collections give real questions with judged passages: every judged passage for
60 questions per node, then filler from the same topic up to the budget. overlay.py adds what
LoTTE lacks. Chunks are estimated high: 2,500 here came to about 2,000 indexed.
"""
import json
import os
import random
import sys
from pathlib import Path

import overlay

ROOT = Path(os.environ.get("FLEET_ROOT", Path.home() / "swarm-fleet"))
LOTTE = ROOT / "data/lotte/lotte"
BUDGET = int(sys.argv[1]) if len(sys.argv) > 1 else 2500
SMALL = 500  # the second workspace only has to exist
# node: its collection. Two nodes share a collection on purpose: same topic, different passages.
NODES = {"lifestyle-a": "lifestyle/dev", "lifestyle-b": "lifestyle/test", "recreation-a": "recreation/dev", "recreation-b": "recreation/test",
         "science-a": "science/dev", "science-b": "science/test", "technology-a": "technology/dev", "technology-b": "technology/test",
         "writing-a": "writing/dev", "writing-b": "writing/test", "extra-a": "technology/test", "extra-b": "science/test",
         "bravo-a": "writing/dev", "bravo-b": "lifestyle/test"}


def chunks(text: str) -> int:
    return max(1, len(text) // 700 + 1)


def main() -> None:
    key: list[dict] = []
    report: dict = {}
    collections: dict = {}
    for node, col in NODES.items():
        if col not in collections:
            texts = {}
            with open(LOTTE / col / "collection.tsv", encoding="utf-8") as f:
                for line in f:
                    pid, _, text = line.rstrip("\n").partition("\t")
                    texts[int(pid)] = text
            with open(LOTTE / col / "qas.search.jsonl", encoding="utf-8") as f:
                questions = [json.loads(line) for line in f]
            random.Random(col).shuffle(questions)
            collections[col] = (texts, questions, set())
        texts, questions, used = collections[col]
        small = node.startswith("bravo")
        budget = SMALL if small else BUDGET
        r = random.Random(node)
        asked, chosen, n = [], [], 0
        for q in questions:
            if len(asked) >= (15 if small else 60):
                break
            pids = q["answer_pids"]
            if not 1 <= len(pids) <= 12 or set(pids) & used or any(p not in texts for p in pids):
                continue
            asked.append(q)
            used.update(pids)
            chosen += pids
            n += sum(chunks(texts[p]) for p in pids)
        judged = len(chosen)
        for p in r.sample(sorted(texts), min(len(texts), budget * 2)):
            if n >= budget:
                break
            if p not in used and len(texts[p]) <= 2500:
                used.add(p)
                chosen.append(p)
                n += chunks(texts[p])
        r.shuffle(chosen)
        corpus = ROOT / "nodes" / node / "corpus"
        (corpus / "lotte").mkdir(parents=True, exist_ok=True)
        for i in range(0, len(chosen), 150):
            name = f"{col.split('/')[0]}-{i // 150:04d}.md"
            (corpus / "lotte" / name).write_text("\n\n".join(texts[p].strip() for p in chosen[i:i + 150]) + "\n", encoding="utf-8")
        key += [{"id": f"{node}-q{q['qid']}", "kind": "lotte", "node": node, "question": q["query"], "collection": col,
                 "judged": [texts[p][:80] for p in q["answer_pids"]]} for q in asked]
        key += overlay.build(node, corpus)
        report[node] = {"passages": len(chosen), "judged": judged, "questions": len(asked), "est_chunks": n}
        print(node, report[node], flush=True)
    (ROOT / "data").mkdir(exist_ok=True)
    (ROOT / "data/answer-key.json").write_text(json.dumps(key, indent=0))
    (ROOT / "data/corpus-report.json").write_text(json.dumps(report, indent=1))
    print(f"{len(key)} key entries")


if __name__ == "__main__":
    main()
