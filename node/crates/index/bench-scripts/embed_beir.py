"""Embeds whole BEIR corpora (one vector per document, "title text" as BEIR
does) and their test queries with BAAI/bge-small-en-v1.5, for a judged
comparison of float32 exact search against the bit codes.

usage: embed_beir.py OUT_DIR THREADS SET [SET...]
writes OUT_DIR/SET/{docs.f32,docs.ids,queries.f32,queries.ids,qrels.tsv}
"""
import json, os, shutil, sys, time
from pathlib import Path

out, threads, sets = Path(sys.argv[1]), int(sys.argv[2]), sys.argv[3:]
os.environ["OMP_NUM_THREADS"] = str(threads)
import numpy as np, torch
torch.set_num_threads(threads)
from sentence_transformers import SentenceTransformer

m = SentenceTransformer("BAAI/bge-small-en-v1.5", device="cpu")
beir = Path.home() / "swarm-router-lab/data/beir"
for name in sets:
    base = beir / name / name
    d = out / name
    d.mkdir(parents=True, exist_ok=True)
    qrels = (base / "qrels/test.tsv").read_text().splitlines()[1:]
    qids = []
    seen = set()
    for l in qrels:
        q = l.split("\t")[0]
        if q not in seen:
            seen.add(q)
            qids.append(q)
    qtext = {}
    for l in (base / "queries.jsonl").open():
        o = json.loads(l)
        qtext[o["_id"]] = o["text"]
    ids, docs = [], []
    for l in (base / "corpus.jsonl").open():
        o = json.loads(l)
        ids.append(o["_id"])
        docs.append((o.get("title", "") + " " + o["text"]).strip())
    t0 = time.time()
    qv = m.encode([qtext[q] for q in qids], batch_size=64, normalize_embeddings=True, convert_to_numpy=True)
    order = sorted(range(len(docs)), key=lambda i: -len(docs[i]))
    dv = np.zeros((len(docs), 384), dtype="<f4")
    for s in range(0, len(order), 2048):
        idx = order[s:s + 2048]
        dv[idx] = m.encode([docs[i] for i in idx], batch_size=32, normalize_embeddings=True, convert_to_numpy=True)
        print(f"{name} {s + len(idx)}/{len(docs)} {time.time()-t0:.0f}s", flush=True)
    dv.tofile(d / "docs.f32")
    qv.astype("<f4").tofile(d / "queries.f32")
    (d / "docs.ids").write_text("\n".join(ids) + "\n")
    (d / "queries.ids").write_text("\n".join(qids) + "\n")
    shutil.copy(base / "qrels/test.tsv", d / "qrels.tsv")
print("done", flush=True)
