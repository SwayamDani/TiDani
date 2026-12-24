"""Embeds a sample of the index benchmark corpus and BEIR queries with the
aligner's model (BAAI/bge-small-en-v1.5, 384 dims, normalised, no query
prefix: the aligner's embed_query encodes the bare text).

Chunk selection and chunking replicate index-bench's corpus::select and
chunk::chunk (class quotas over MANIFEST.tsv order; ~1600 chars, 600 for
CJK, cut at a line end when it is past half the chunk).

usage: embed_corpus.py CORPUS_DIR OUT_DIR MAX_CHUNKS THREADS
writes docs.f32 (n x 384 float32 LE), docs.tsv, queries.f32, queries.tsv
"""
import json, os, sys, time
from pathlib import Path

corpus, out, max_chunks, threads = Path(sys.argv[1]), Path(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
os.environ["OMP_NUM_THREADS"] = str(threads)
import numpy as np, torch
torch.set_num_threads(threads)
from sentence_transformers import SentenceTransformer

SHARE = {"prose": 0.45, "code": 0.40, "html": 0.12, "cjk": 0.03}
CHARS = {"prose": 1600, "code": 1600, "html": 1600, "cjk": 600}


def select():
    used = {k: 0 for k in SHARE}
    outl = []
    for line in (corpus / "MANIFEST.tsv").read_text().splitlines():
        cls, rel, nbytes = line.split("\t")
        quota = round(max_chunks * SHARE[cls])
        if used[cls] >= quota:
            continue
        per = CHARS[cls] * 3 if cls == "cjk" else CHARS[cls]
        used[cls] += -(-int(nbytes) // per)
        outl.append((cls, rel))
    return outl


def chunk(text, target):
    # Port of chunk::chunk over code points.
    out, start, chars, last_nl = [], 0, 0, None
    for i, c in enumerate(text):
        chars += 1
        if c == "\n":
            last_nl = i + 1
        if chars >= target:
            if last_nl is not None and last_nl > start and (last_nl - start) * 2 > (i - start):
                cut = last_nl
            else:
                cut = i + 1
            out.append((start, cut))
            start = cut
            chars = (i + 1) - start
            last_nl = None
    if start < len(text) and text[start:].strip():
        out.append((start, len(text)))
    return out


docs, meta = [], []
for cls, rel in select():
    t = (corpus / rel).read_text()
    for n, (s, e) in enumerate(chunk(t, CHARS[cls])):
        docs.append(t[s:e])
        meta.append(f"{cls}\t{rel}\t{n}")
print(f"{len(docs)} chunks", flush=True)

beir = Path.home() / "swarm-router-lab/data/beir"
queries, qmeta = [], []
for name, limit in [("fiqa", None), ("scifact", None), ("nfcorpus", None), ("arguana", 300)]:
    base = beir / name / name
    ids = []
    seen = set()
    for l in (base / "qrels/test.tsv").read_text().splitlines()[1:]:
        q = l.split("\t")[0]
        if q not in seen:
            seen.add(q)
            ids.append(q)
    if limit:
        ids = ids[:limit]
    text = {}
    for l in (base / "queries.jsonl").open():
        o = json.loads(l)
        text[o["_id"]] = o["text"]
    for q in ids:
        queries.append(text[q])
        qmeta.append(f"{name}\t{q}")
print(f"{len(queries)} queries", flush=True)

m = SentenceTransformer("BAAI/bge-small-en-v1.5", device="cpu")
out.mkdir(parents=True, exist_ok=True)
t0 = time.time()
qv = m.encode(queries, batch_size=64, normalize_embeddings=True, convert_to_numpy=True).astype("<f4")
qv.tofile(out / "queries.f32")
(out / "queries.tsv").write_text("\n".join(qmeta) + "\n")
print(f"queries done {time.time()-t0:.0f}s", flush=True)
# Longest first keeps padding low; written back in corpus order.
order = sorted(range(len(docs)), key=lambda i: -len(docs[i]))
dv = np.zeros((len(docs), 384), dtype="<f4")
B = 2048
for s in range(0, len(order), B):
    idx = order[s:s + B]
    dv[idx] = m.encode([docs[i] for i in idx], batch_size=32, normalize_embeddings=True, convert_to_numpy=True)
    print(f"{s + len(idx)}/{len(docs)} {time.time()-t0:.0f}s", flush=True)
dv.tofile(out / "docs.f32")
(out / "docs.tsv").write_text("\n".join(meta) + "\n")
print("done", flush=True)
