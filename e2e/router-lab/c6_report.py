"""c6_report.py FILE [FILE...]: the C6 table (markdown) from c6.py results, per size and arm at q = 1, 50, 200, 1000."""
import json
import sys
from pathlib import Path


def f(v: float | None, d: int = 2) -> str:
    return "-" if v is None else f"{v:.{d}f}"


def main() -> None:
    for path in sys.argv[1:]:
        res = json.loads(Path(path).read_text())
        print(f"\n### {Path(path).name} (Bloom terms: {res['terms']}, arm options {res['armOptions']})\n")
        for size, body in res["sizes"].items():
            fl = body["filter"]
            print(f"**{size} computers**: filter {fl[0]['mode']}, terms inserted per computer {sum(x['terms_inserted_mean'] for x in fl) / len(fl):.0f}, "
                  f"mean bits {sum(x['bits_mean'] for x in fl) / len(fl):.0f}, filters over the cap {sum(x['filters_over_cap'] for x in fl)}, "
                  f"measured FPR mean {sum(x['fpr_mean'] for x in fl) / len(fl):.4f} (max {max(x['fpr_max'] for x in fl):.4f})\n")
            print("| arm | q | hit | node recall | route-alone hit | asked | Bloom matched (false-only) | Bloom coverage | switch-offs |")
            print("|---|---|---|---|---|---|---|---|---|")
            for arm, agg in body["arms"].items():
                for c, row in agg["checkpoints"].items():
                    cum = row["cum"]
                    off = agg["autoOffs"]["mean"] if c == "1000" else None
                    print(f"| {arm} | {c} | {f(cum['hit']['mean'], 3)} | {f(cum['nodeRecall']['mean'], 3)} | {f(cum['chosenHit']['mean'], 3)} | {f(cum['asked']['mean'], 1)} | "
                          f"{f(cum['bloomMatched']['mean'], 1)} ({f(cum['bloomFalse']['mean'], 1)}) | {f(cum['bloomCover']['mean'], 2)} | {f(off, 1)} |")
            print()


if __name__ == "__main__":
    main()
