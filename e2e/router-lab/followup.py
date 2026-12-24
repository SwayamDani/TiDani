"""followup.py: after lab.py. More centroids, and a cascade: tier 0 narrows, a probe of those few picks the final nodes."""
import json

import lab
import numpy as np

e = lab.ROOT / "embedded"
p, q = np.load(e / "passages.npy"), np.load(e / "questions.npy")
truth = json.loads((e / "questions.json").read_text())["truth"]
r = np.random.default_rng(7)
out = []
for size in (100, 1000):
    for layout in ("topic", "overlap"):
        nodes = lab.shard(p, size, layout, r)
        t = lab.truth_matrix(truth, nodes)
        keep = t.any(1)
        probe = lab.probe_scores(q, p, nodes)
        row = {"size": size, "layout": layout, "centroids": {}, "cascade": {}}
        best = None
        for k in (4, 8, 16, 32):
            cents = lab.centroids(p, nodes, k)
            s = np.stack([(q @ c.T).max(1) for c in cents], axis=1)
            row["centroids"][k] = lab.asked_for(s[keep], t[keep])[:2]
            best = s
        order = np.argsort(-best, axis=1)
        for probed in (16, 32, 64, 128):
            if probed >= size:
                continue
            mask = np.zeros_like(best, dtype=bool)
            np.put_along_axis(mask, order[:, :probed], True, 1)
            s = np.where(mask, probe, -np.inf)
            row["cascade"][probed] = lab.asked_for(s[keep], t[keep])[:2]
            ranks = np.take_along_axis(t, np.argsort(-s, axis=1), 1)[keep]
            row["cascade"][probed] = (*row["cascade"][probed], float(ranks[:, :4].any(1).mean()))
        out.append(row)
        print(size, layout, json.dumps({a: row[a] for a in ("centroids", "cascade")}), flush=True)
(lab.ROOT / "followup.json").write_text(json.dumps(out, indent=1))
