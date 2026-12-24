"""prepare.py [passages-per-domain] [--extend-only] [--dry-run]: sample LoTTE and embed it with the nodes' model.

main() writes the search set to embedded/. extend() adds LoTTE forum questions and four BEIR datasets
after those rows, into embedded/ext/. --extend-only skips main(). --dry-run samples, downloads and counts
but loads no model and writes nothing. PER_DOMAIN must be the value main() was run with: extend() checks
its sample against embedded/domains.npy and stops if they differ.
"""
import argparse
import json
import os

# LAB_DEVICE=cpu embeds on the processor (4 workers of 4 threads) when there is no usable GPU.
_THREADS = "4" if os.environ.get("LAB_DEVICE") == "cpu" else "1"
os.environ.setdefault("OMP_NUM_THREADS", _THREADS)  # one thread per worker: they'd fight over the cores otherwise
os.environ.setdefault("MKL_NUM_THREADS", _THREADS)

import random
import shutil
import subprocess
import time
import urllib.request
import zipfile
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path

import numpy as np

ROOT = Path(os.environ.get("LAB_ROOT", Path.home() / "swarm-router-lab"))
LOTTE = ROOT / "data/lotte"
BEIR = ROOT / "data/beir"
MODEL = "BAAI/bge-small-en-v1.5"
DIM = 384  # bge-small-en-v1.5
DOMAINS = ("writing", "recreation", "science", "technology", "lifestyle")
BEIR_NAMES = ("scifact", "fiqa", "nfcorpus", "arguana")  # trec-covid: only 50 test queries, left out
ALL_DOMAINS = [*DOMAINS, *(f"beir-{name}" for name in BEIR_NAMES)]
PER_DOMAIN = 40_000  # from argv in __main__
CODEBOOK_PER_DOMAIN = 20_000
QUESTIONS_PER_DOMAIN = 500
FORUM_QUESTIONS = 500
FORUM_MAX_ANSWERS = 20
BEIR_QUESTIONS = 500
BEIR_PASSAGE_CAP = 15_000
BEIR_CODEBOOK = 3_000
BEIR_URL = "https://public.ukp.informatik.tu-darmstadt.de/thakur/BEIR/datasets/{name}.zip"
USER_AGENT = "Mozilla/5.0 (swarm-router-lab prepare.py)"
DOWNLOAD_ATTEMPTS = 4
MAX_CHARS = 1_500
SLICE = 2_048
# One is as fast as four, and a laptop GPU held at its limit dropped off the bus (Xid 79).
WORKERS = ["cpu"] * 4 if os.environ.get("LAB_DEVICE") == "cpu" else ["cuda:0"]
PAUSE_AT, RESUME_AT = 80, 70  # degrees


def temperature() -> int:
    return int(subprocess.run(["nvidia-smi", "--query-gpu=temperature.gpu", "--format=csv,noheader"], capture_output=True, text=True, check=True).stdout)


def cool() -> None:
    if temperature() < PAUSE_AT:
        return
    print("cooling", temperature(), flush=True)
    while temperature() > RESUME_AT:
        time.sleep(5)


class Embedder:
    """The one model and worker pool for main() and extend(); `total` is the work this run covers."""

    def __init__(self, dry_run: bool):
        self.dry_run = dry_run
        self.total = 0
        self.done = 0
        self.started = time.time()
        self.model = None
        self.pool = None
        if not dry_run:
            (ROOT / "embedded/parts").mkdir(parents=True, exist_ok=True)

    def _ensure_model(self) -> None:
        if self.model is None:
            from sentence_transformers import SentenceTransformer  # lazy: dry runs and fully cached runs never load torch

            self.model = SentenceTransformer(MODEL, device="cpu")
            self.pool = self.model.start_multi_process_pool(target_devices=WORKERS)

    def close(self) -> None:
        if self.pool is not None:
            self.model.stop_multi_process_pool(self.pool)
            self.pool = None

    def embed(self, name: str, domain: str, texts: list[str]) -> np.ndarray:
        """`texts`' vectors, in slices so progress shows, and kept: a stopped run resumes from here."""
        path = ROOT / f"embedded/parts/{domain}-{name}.npy"
        if path.exists():
            found = np.load(path)
            if len(found) == len(texts):
                self.done += len(texts)
                return found
            print(f"{path.name}: {len(found)} rows cached for {len(texts)} texts, embedding again", flush=True)
        if self.dry_run:
            self.done += len(texts)
            return np.broadcast_to(np.zeros((1, DIM), np.float32), (len(texts), DIM))  # shape only, no memory
        if not texts:
            found = np.zeros((0, DIM), np.float32)
            np.save(path, found)
            return found
        self._ensure_model()
        parts = []
        for i in range(0, len(texts), SLICE):
            part = texts[i:i + SLICE]
            parts.append(self.model.encode(part, pool=self.pool, batch_size=64, chunk_size=512, normalize_embeddings=True, show_progress_bar=False, convert_to_numpy=True))
            self.done += len(part)
            cool()
            seconds = time.time() - self.started
            (ROOT / "progress.json").write_text(json.dumps({
                "domain": domain, "part": name, "part_done": i + len(part), "part_total": len(texts), "done": self.done, "total": self.total, "seconds": seconds,
            }))
        found = np.vstack(parts).astype(np.float32)
        np.save(path, found)
        return found


def read_passages(path: Path) -> dict[int, str]:
    found = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            pid, _, text = line.rstrip("\n").partition("\t")
            found[int(pid)] = text[:MAX_CHARS]
    return found


def read_questions(path: Path) -> dict[int, str]:
    with open(path, encoding="utf-8") as f:
        return {int(q): text for q, text in (line.rstrip("\n").split("\t", 1) for line in f)}


@dataclass
class Sample:
    r: random.Random  # positioned after the passage sample: main() draws its codebook from it
    test: dict[int, str]
    asked: dict[int, str]
    chosen: list[dict]
    pids: list[int]  # the domain's node passages, in embedding order


def sample_lotte(domain: str) -> Sample:
    """The search sample. Same draws in the same order every time, so extend() finds main()'s rows."""
    r = random.Random(domain)
    test = read_passages(LOTTE / domain / "test/collection.tsv")
    asked = read_questions(LOTTE / domain / "test/questions.search.tsv")
    with open(LOTTE / domain / "test/qas.search.jsonl", encoding="utf-8") as f:
        judged = [json.loads(line) for line in f]
    r.shuffle(judged)
    chosen = [q for q in judged if q["answer_pids"] and all(p in test for p in q["answer_pids"])][:QUESTIONS_PER_DOMAIN]
    must = {p for q in chosen for p in q["answer_pids"]}
    rest = r.sample(sorted(set(test) - must), min(PER_DOMAIN - len(must), len(test) - len(must)))
    return Sample(r, test, asked, chosen, sorted(must) + rest)


def main(emb: Embedder) -> None:
    emb.total += len(DOMAINS) * (PER_DOMAIN + CODEBOOK_PER_DOMAIN + QUESTIONS_PER_DOMAIN)
    rows, vectors, questions, q_vectors, q_truth, anchors = [], [], [], [], [], []
    start = 0
    for d, domain in enumerate(DOMAINS):
        s = sample_lotte(domain)
        pids = s.pids
        index = {p: start + i for i, p in enumerate(pids)}
        vectors.append(emb.embed("passages", domain, [s.test[p] for p in pids]))
        rows += [d] * len(pids)
        for q in s.chosen:
            questions.append({"domain": d, "text": s.asked[q["qid"]]})
            q_truth.append([index[p] for p in q["answer_pids"]])
        q_vectors.append(emb.embed("questions", domain, [s.asked[q["qid"]] for q in s.chosen]))
        start += len(pids)
        dev = read_passages(LOTTE / domain / "dev/collection.tsv")
        anchors.append(emb.embed("codebook", domain, [dev[p] for p in s.r.sample(sorted(dev), min(CODEBOOK_PER_DOMAIN, len(dev)))]))
        print(domain, len(pids), "passages", len(s.chosen), "questions", flush=True)
        del s
    if emb.dry_run:
        return
    (ROOT / "embedded").mkdir(parents=True, exist_ok=True)
    np.save(ROOT / "embedded/passages.npy", np.vstack(vectors).astype(np.float32))
    np.save(ROOT / "embedded/domains.npy", np.array(rows, dtype=np.int8))
    np.save(ROOT / "embedded/questions.npy", np.vstack(q_vectors).astype(np.float32))
    np.save(ROOT / "embedded/dev.npy", np.vstack(anchors).astype(np.float32))
    np.save(ROOT / "embedded/dev_domains.npy", np.concatenate([[d] * len(a) for d, a in enumerate(anchors)]).astype(np.int8))
    (ROOT / "embedded/questions.json").write_text(json.dumps({"questions": questions, "truth": q_truth}))


# ---- extension: LoTTE forum questions and BEIR --------------------------------------------------

@dataclass
class ForumPlan:
    domain: str
    d: int
    questions: list[str]
    answers: list[list[int]]  # answer pids per question
    extra_pids: list[int]  # answer passages outside the domain's sample, sorted
    extra_texts: list[str]
    extra_index: dict[int, int]  # pid -> position in extra_pids
    in_sample: dict[int, int]  # pid -> row in the original passages.npy
    skipped: Counter
    extra_start: int = field(default=0)  # first row of this domain's extras in ext/passages.npy


def plan_forum(domain: str, d: int, sample: Sample, start: int, search_texts: set[str]) -> ForumPlan:
    asked = read_questions(LOTTE / domain / "test/questions.forum.tsv")
    with open(LOTTE / domain / "test/qas.forum.jsonl", encoding="utf-8") as f:
        judged = [json.loads(line) for line in f]
    random.Random(f"{domain}-forum").shuffle(judged)
    skipped, kept = Counter(), []
    for q in judged:
        if len(kept) == FORUM_QUESTIONS:
            break
        pids = [int(p) for p in q["answer_pids"]]
        if not pids or len(pids) > FORUM_MAX_ANSWERS or any(p not in sample.test for p in pids):
            skipped["answers missing or too many"] += 1
            continue
        text = asked.get(int(q["qid"]))
        if text is None:
            skipped["no question text"] += 1
            continue
        if text.strip() in search_texts:
            skipped["same text as a search question"] += 1
            continue
        kept.append((text, pids))
    in_sample = set(sample.pids)
    extra_pids = sorted({p for _, pids in kept for p in pids} - in_sample)
    return ForumPlan(
        domain=domain, d=d,
        questions=[text for text, _ in kept], answers=[pids for _, pids in kept],
        extra_pids=extra_pids, extra_texts=[sample.test[p] for p in extra_pids],
        extra_index={p: i for i, p in enumerate(extra_pids)},
        in_sample={p: start + i for i, p in enumerate(sample.pids)},
        skipped=skipped,
    )


def download(url: str, dest: Path) -> None:
    """Fetch to dest.part, renamed on success. Every failed attempt, and an interrupt, leaves no partial file."""
    tmp = dest.with_name(dest.name + ".part")
    for attempt in range(1, DOWNLOAD_ATTEMPTS + 1):
        try:
            request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
            with urllib.request.urlopen(request, timeout=120) as response, open(tmp, "wb") as out:
                expected = response.headers.get("Content-Length")
                shutil.copyfileobj(response, out, 1 << 20)
            if expected is not None and tmp.stat().st_size != int(expected):
                raise OSError(f"short download: {tmp.stat().st_size} of {expected} bytes")
        except Exception as e:
            tmp.unlink(missing_ok=True)
            if attempt == DOWNLOAD_ATTEMPTS:
                raise
            print(f"  {dest.name}: attempt {attempt} failed ({e}), retrying", flush=True)
            time.sleep(2 ** attempt)
        except BaseException:
            tmp.unlink(missing_ok=True)
            raise
        else:
            os.replace(tmp, dest)
            return


def unpack(zip_path: Path, dest: Path) -> None:
    """Extract into dest. A bad or interrupted archive is removed, so the next run downloads it again."""
    try:
        dest.mkdir(parents=True, exist_ok=True)
        root = dest.resolve()
        with zipfile.ZipFile(zip_path) as zf:
            for member in zf.namelist():
                if root not in (root / member).resolve().parents:
                    raise ValueError(f"unsafe path in {zip_path.name}: {member}")
            zf.extractall(dest)
    except BaseException:
        shutil.rmtree(dest, ignore_errors=True)
        zip_path.unlink(missing_ok=True)
        raise


def beir_dir(name: str) -> Path:
    """The extracted dataset folder: BEIR zips keep their files under a folder of their own."""
    def find() -> Path | None:
        if not (BEIR / name).exists():
            return None
        for corpus in sorted((BEIR / name).rglob("corpus.jsonl")):
            if (corpus.parent / "queries.jsonl").exists() and (corpus.parent / "qrels/test.tsv").exists():
                return corpus.parent
        return None

    found = find()
    if found is not None:
        return found
    zip_path = BEIR / f"{name}.zip"
    if not zip_path.exists():
        BEIR.mkdir(parents=True, exist_ok=True)
        print(f"downloading beir-{name}", flush=True)
        download(BEIR_URL.format(name=name), zip_path)
    unpack(zip_path, BEIR / name)
    found = find()
    if found is None:
        shutil.rmtree(BEIR / name, ignore_errors=True)
        raise RuntimeError(f"{name}.zip has no corpus.jsonl beside queries.jsonl and qrels/test.tsv")
    return found


def passage_text(title: str, text: str) -> str:
    return (f"{title}. {text}" if title.strip() else text)[:MAX_CHARS]


@dataclass
class Beir:
    corpus: dict[str, str]  # doc id -> passage text
    queries: dict[str, str]
    relevant: dict[str, set[str]]  # test queries with at least one relevant doc in the corpus


def load_beir(name: str) -> Beir:
    base = beir_dir(name)
    corpus, queries = {}, {}
    with open(base / "corpus.jsonl", encoding="utf-8") as f:
        for line in f:
            doc = json.loads(line)
            corpus[doc["_id"]] = passage_text(doc.get("title") or "", doc.get("text") or "")
    with open(base / "queries.jsonl", encoding="utf-8") as f:
        for line in f:
            q = json.loads(line)
            queries[q["_id"]] = q["text"][:MAX_CHARS]
    relevant: dict[str, set[str]] = {}
    with open(base / "qrels/test.tsv", encoding="utf-8") as f:
        next(f, None)  # header: query-id, corpus-id, score
        for line in f:
            parts = line.rstrip("\n").split("\t")
            if len(parts) != 3:
                continue
            qid, did, score = parts
            if float(score) > 0 and did in corpus and qid in queries:
                relevant.setdefault(qid, set()).add(did)
    return Beir(corpus, queries, relevant)


@dataclass
class BeirPlan:
    name: str
    passages: list[str]
    questions: list[str]
    truth: list[list[int]]  # rows into this dataset's passages
    codebook: list[str]
    must: int
    fill: int


def plan_beir(name: str) -> BeirPlan:
    data = load_beir(name)
    r = random.Random(f"beir-{name}")
    usable = sorted(data.relevant)
    r.shuffle(usable)
    chosen = usable[:BEIR_QUESTIONS]
    must = sorted({did for qid in chosen for did in data.relevant[qid]})
    others = sorted(set(data.corpus) - set(must))
    fill = r.sample(others, min(max(0, BEIR_PASSAGE_CAP - len(must)), len(others)))
    ids = must + fill
    index = {did: i for i, did in enumerate(ids)}
    left = sorted(set(data.corpus) - set(ids))
    codebook = r.sample(left, min(BEIR_CODEBOOK, len(left)))
    return BeirPlan(
        name=name,
        passages=[data.corpus[did] for did in ids],
        questions=[data.queries[qid] for qid in chosen],
        truth=[sorted(index[did] for did in data.relevant[qid]) for qid in chosen],
        codebook=[data.corpus[did] for did in codebook],
        must=len(must), fill=len(fill),
    )


def check_block(domains: np.ndarray, start: int, n: int, d: int) -> None:
    if start + n > len(domains) or not np.all(domains[start:start + n] == d):
        raise RuntimeError(f"embedded/domains.npy rows {start}..{start + n} are not domain {d}: the sample no longer matches the original passages (was PER_DOMAIN changed?)")


def extend(emb: Embedder) -> None:
    """Add LoTTE forum questions and BEIR after main()'s rows, into embedded/ext/."""
    e = ROOT / "embedded"
    base_p = np.load(e / "passages.npy", mmap_mode="r")
    base_dom = np.load(e / "domains.npy")
    base_q = np.load(e / "questions.npy", mmap_mode="r")
    base_meta = json.loads((e / "questions.json").read_text(encoding="utf-8"))
    base_dev = np.load(e / "dev.npy", mmap_mode="r")
    base_dev_dom = np.load(e / "dev_domains.npy")
    n0, q0, dev0 = len(base_p), len(base_q), len(base_dev)
    if (base_p.shape[1] != DIM or base_dev.shape[1] != DIM or len(base_dom) != n0 or len(base_meta["questions"]) != q0
            or len(base_meta["truth"]) != q0 or len(base_dev_dom) != dev0):
        raise RuntimeError("embedded/ set is inconsistent: run main() first")

    search_texts: list[set[str]] = [set() for _ in DOMAINS]
    for q in base_meta["questions"]:
        search_texts[q["domain"]].add(q["text"].strip())

    forum, start = [], 0
    for d, domain in enumerate(DOMAINS):
        sample = sample_lotte(domain)
        check_block(base_dom, start, len(sample.pids), d)
        plan = plan_forum(domain, d, sample, start, search_texts[d])
        start += len(sample.pids)
        forum.append(plan)
        note = "".join(f", {n} skipped: {why}" for why, n in plan.skipped.items())
        print(f"{domain} forum: {len(plan.questions)} questions, {len(plan.extra_pids)} new passages{note}", flush=True)
        del sample

    beir = []
    for name in BEIR_NAMES:
        bp = plan_beir(name)
        beir.append(bp)
        print(f"beir-{name}: {len(bp.questions)} questions, {len(bp.passages)} passages ({bp.must} relevant + {bp.fill} filler), {len(bp.codebook)} codebook", flush=True)
    print("trec-covid: skipped, only 50 test queries", flush=True)

    cursor = n0
    for plan in forum:
        plan.extra_start = cursor
        cursor += len(plan.extra_pids)
    beir_start = []
    for bp in beir:
        beir_start.append(cursor)
        cursor += len(bp.passages)
    emb.total += sum(len(p.extra_pids) + len(p.questions) for p in forum) + sum(len(b.passages) + len(b.questions) + len(b.codebook) for b in beir)

    extra_vecs = [emb.embed("forum-extra", p.domain, p.extra_texts) for p in forum]
    forum_q = [emb.embed("forum-questions", p.domain, p.questions) for p in forum]
    beir_p, beir_q, beir_c = [], [], []
    for bp in beir:
        key = f"beir-{bp.name}"
        beir_p.append(emb.embed("passages", key, bp.passages))
        beir_q.append(emb.embed("questions", key, bp.questions))
        beir_c.append(emb.embed("codebook", key, bp.codebook))

    questions = [{"domain": q["domain"], "kind": "search", "text": q["text"]} for q in base_meta["questions"]]
    truth = [list(t) for t in base_meta["truth"]]
    for plan in forum:
        for text, answers in zip(plan.questions, plan.answers, strict=True):
            questions.append({"domain": plan.d, "kind": "forum", "text": text})
            truth.append([plan.in_sample[p] if p in plan.in_sample else plan.extra_start + plan.extra_index[p] for p in answers])
    for i, bp in enumerate(beir):
        for text, local in zip(bp.questions, bp.truth, strict=True):
            questions.append({"domain": len(DOMAINS) + i, "kind": "beir", "text": text})
            truth.append([beir_start[i] + j for j in local])

    n_total = cursor
    q_total = len(questions)
    dev_total = dev0 + sum(len(b.codebook) for b in beir)
    if len(truth) != q_total or any(j >= n_total for t in truth for j in t):
        raise RuntimeError("truth indices do not fit the extended passages")
    print(f"ext: passages {n0} + {n_total - n0} new = {n_total}; questions {q0} + {q_total - q0} new = {q_total}; dev {dev0} + {dev_total - dev0} new = {dev_total}", flush=True)
    if emb.dry_run:
        print("dry run: nothing embedded or written", flush=True)
        return

    out = e / "ext"
    out.mkdir(parents=True, exist_ok=True)
    np.save(out / "passages.npy", np.concatenate([np.asarray(base_p, np.float32), *extra_vecs, *beir_p]).astype(np.float32))
    np.save(out / "domains.npy", np.concatenate([base_dom, *[np.full(len(p.extra_pids), p.d, np.int8) for p in forum], *[np.full(len(b.passages), len(DOMAINS) + i, np.int8) for i, b in enumerate(beir)]]).astype(np.int8))
    np.save(out / "questions.npy", np.concatenate([np.asarray(base_q, np.float32), *forum_q, *beir_q]).astype(np.float32))
    np.save(out / "dev.npy", np.concatenate([np.asarray(base_dev, np.float32), *beir_c]).astype(np.float32))
    np.save(out / "dev_domains.npy", np.concatenate([base_dev_dom, *[np.full(len(b.codebook), len(DOMAINS) + i, np.int8) for i, b in enumerate(beir)]]).astype(np.int8))
    (out / "questions.json").write_text(json.dumps({"domains": ALL_DOMAINS, "questions": questions, "truth": truth}), encoding="utf-8")
    print(f"wrote {out}", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Sample LoTTE, embed it, then extend it with LoTTE forum questions and BEIR.")
    parser.add_argument("passages_per_domain", nargs="?", type=int, default=40_000)
    parser.add_argument("--extend-only", action="store_true", help="skip main(); extend the existing embedded/ set")
    parser.add_argument("--dry-run", action="store_true", help="sample, download and count; load no model and write nothing")
    args = parser.parse_args()
    PER_DOMAIN = args.passages_per_domain
    emb = Embedder(args.dry_run)
    try:
        if not args.extend_only:
            main(emb)
        extend(emb)
    finally:
        emb.close()
