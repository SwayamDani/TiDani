"""Writes src/swarm_contracts/data/vectors/routing.json (deterministic).

An implementation of the filter keying and Bloom probing independent of swarm_contracts.routing:
it uses hashlib/hmac directly, so the test comparing the two is a real cross-check.

    python shared/scripts/gen_routing_vectors.py
"""

from __future__ import annotations

import base64
import copy
import hashlib
import hmac
import json
from collections.abc import Callable
from pathlib import Path
from typing import Any

OUT = Path(__file__).resolve().parents[1] / "src" / "swarm_contracts" / "data" / "vectors" / "routing.json"
MASK = (1 << 64) - 1
KEY_A = bytes(range(32))
KEY_B = bytes([0xAB]) * 32
DIM = 8
KEY_ID = "ws-2026-11"


def b64(raw: bytes) -> str:
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode("ascii")


def unb64(text: str) -> bytes:
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


def filter_key(routing_key: bytes, kind: str, lo: str, hi: str) -> bytes:
    msg = b"swarm-routing-filter/v1" + b"\0" + kind.encode() + b"\0" + lo.encode() + b"\0" + hi.encode()
    return hmac.new(routing_key, msg, hashlib.sha256).digest()


def probes(key: bytes, term: str, m: int, k: int) -> list[int]:
    digest = hmac.new(key, term.encode("utf-8"), hashlib.sha256).digest()[:16]
    h1 = int.from_bytes(digest[:8], "big")
    h2 = int.from_bytes(digest[8:], "big") | 1
    return [((h1 + i * h2) & MASK) % m for i in range(k)]


def build(key: bytes, terms: list[str], m: int, k: int) -> bytes:
    body = bytearray((m + 7) // 8)
    for term in terms:
        for bit in probes(key, term, m, k):
            body[bit // 8] |= 1 << (bit % 8)
    return bytes([1, k]) + m.to_bytes(4, "little") + bytes(body)


def absent_terms(key: bytes, bits: bytes, count: int = 4) -> list[str]:
    m = int.from_bytes(bits[2:6], "little")
    body = bits[6:]
    out: list[str] = []
    n = 0
    while len(out) < count:
        term = f"absent-term-{n:04d}"
        n += 1
        if not all(body[b // 8] & (1 << (b % 8)) for b in probes(key, term, m, bits[1])):
            out.append(term)
    return out


FILTER_SPECS: list[dict[str, Any]] = [
    {"key": KEY_A, "kind": "terms", "lo": "A", "hi": "AZ", "m": 64, "k": 3, "terms": ["inv-2030-00417", "report.pdf"]},
    {
        "key": KEY_A, "kind": "terms", "lo": "H", "hi": "ZZ", "m": 1024, "k": 7,
        "terms": ["inv-2030-00417", "verify_quokka_token", "report.pdf", "e3890-pwr"],
    },
    {
        "key": KEY_B, "kind": "names", "lo": "A", "hi": "AZ", "m": 4096, "k": 7,
        "terms": ["report.pdf", "e3890-pwr", "straße", "inv-2030-00417", "verify_quokka_token"],
    },
    {"key": KEY_B, "kind": "terms", "lo": "B", "hi": "C", "m": 4099, "k": 5, "terms": ["e3890-pwr", "report.pdf"]},
]


def filter_obj(key: bytes, kind: str, lo: str, hi: str, terms: list[str], m: int, k: int) -> dict[str, Any]:
    bits = build(filter_key(key, kind, lo, hi), terms, m, k)
    return {"key_id": KEY_ID, "tokenizer_version": 1, "m": m, "k": k, "bits": b64(bits)}


def centroid(seed: int) -> str:
    return b64(bytes(((seed * 31 + i * 17) % 255) for i in range(DIM)))


def profile(bands: list[dict[str, Any]]) -> dict[str, Any]:
    return {"v": 3, "type": "node_profile", "model": "test-embed", "dimension": DIM, "bands": bands}


def band(lo: str, hi: str, centroids: list[dict[str, Any]], terms: Any = None, names: Any = None) -> dict[str, Any]:
    return {"lo": lo, "hi": hi, "centroids": centroids, "terms": terms, "names": names}


def cen(seed: int, n: int = 20) -> dict[str, Any]:
    return {"c": centroid(seed), "n": n}


def strip_nulls(frame: dict[str, Any]) -> dict[str, Any]:
    """The frame as a sender may write it: null filters left out."""
    out = copy.deepcopy(frame)
    for b in out.get("bands", []):
        for name in ("terms", "names"):
            if b.get(name) is None:
                b.pop(name, None)
    return out


def main() -> None:
    filter_keys = []
    for key in (KEY_A, KEY_B):
        for kind, lo, hi in (("terms", "A", "AZ"), ("names", "A", "AZ"), ("terms", "H", "ZZ"), ("names", "B", "C")):
            filter_keys.append(
                {
                    "routing_key_hex": key.hex(),
                    "kind": kind,
                    "lo": lo,
                    "hi": hi,
                    "filter_key_hex": filter_key(key, kind, lo, hi).hex(),
                }
            )

    filters = []
    for s in FILTER_SPECS:
        fk = filter_key(s["key"], s["kind"], s["lo"], s["hi"])
        bits = build(fk, s["terms"], s["m"], s["k"])
        filters.append(
            {
                "routing_key_hex": s["key"].hex(),
                "kind": s["kind"],
                "lo": s["lo"],
                "hi": s["hi"],
                "m": s["m"],
                "k": s["k"],
                "terms": s["terms"],
                "absent": absent_terms(fk, bits),
                "bits": b64(bits),
            }
        )

    terms_a = filter_obj(KEY_A, "terms", "A", "C", ["inv-2030-00417", "verify_quokka_token"], 4096, 7)
    names_a = filter_obj(KEY_A, "names", "A", "C", ["report.pdf", "e3890-pwr"], 1024, 7)
    terms_b = filter_obj(KEY_A, "terms", "D", "ZZ", ["e3890-pwr"], 1024, 5)

    minimal = profile([band("A", "B", [cen(1)])])
    full = profile(
        [
            band("A", "C", [cen(1), cen(2, 57)], terms_a, names_a),
            band("D", "ZZ", [cen(3)], terms_b, None),
        ]
    )
    empty = profile([])
    only_filters = profile([band("A", "A", [], terms_a, None)])

    cases: list[dict[str, Any]] = []
    prof = "node-routing-v3/node_profile_v3"
    rkey = "node-routing-v3/routing_key"

    def valid(name: str, schema: str, frame: dict[str, Any], parsed: dict[str, Any] | None = None) -> None:
        cases.append({"name": name, "schema": schema, "frame": frame, "valid": True, "parsed": parsed or frame})

    def invalid(name: str, schema: str, frame: dict[str, Any]) -> None:
        cases.append({"name": name, "schema": schema, "frame": frame, "valid": False})

    def mutated(fn: Callable[[dict[str, Any]], object]) -> dict[str, Any]:
        out = copy.deepcopy(full)
        fn(out)
        return out

    valid("v3 minimal: one band, one centroid, no filters", prof, strip_nulls(minimal), minimal)
    valid("v3 full: two bands, centroids, terms and names filters", prof, full)
    valid("v3 empty: no bands", prof, empty)
    valid("v3 band with filters only", prof, only_filters)
    valid(
        "v3 defaults filled: v and type omitted",
        prof,
        {"model": "test-embed", "dimension": DIM, "bands": [{"lo": "A", "hi": "B", "centroids": [cen(1)]}]},
        minimal,
    )
    ok_big_terms = filter_obj(KEY_A, "terms", "A", "C", ["x-1"], 131_072, 3)
    valid("v3 terms m 131072 is within the terms cap", prof, profile([band("A", "C", [], ok_big_terms, None)]))

    invalid("v3 invalid: v 2 with v3 fields", prof, mutated(lambda f: f.update(v=2)))
    invalid("v3 invalid: unknown field", prof, mutated(lambda f: f.update(extra=1)))
    invalid("v3 invalid: centroid n 19", prof, mutated(lambda f: f["bands"][0]["centroids"][0].update(n=19)))
    invalid("v3 invalid: 17 centroids", prof, profile([band("A", "B", [cen(i) for i in range(17)])]))
    invalid(
        "v3 invalid: bits with = padding",
        prof,
        mutated(lambda f: f["bands"][0]["terms"].update(bits=f["bands"][0]["terms"]["bits"] + "=")),
    )

    def k_mismatch(f: dict[str, Any]) -> None:
        raw = bytearray(unb64(f["bands"][0]["terms"]["bits"]))
        raw[1] = 6
        f["bands"][0]["terms"]["bits"] = b64(bytes(raw))

    invalid("v3 invalid: bits header k mismatch", prof, mutated(k_mismatch))

    def len_mismatch(f: dict[str, Any]) -> None:
        f["bands"][0]["terms"]["bits"] = b64(unb64(f["bands"][0]["terms"]["bits"])[:-1])

    invalid("v3 invalid: bits length mismatch", prof, mutated(len_mismatch))
    invalid(
        "v3 invalid: bits non-alphabet character",
        prof,
        mutated(lambda f: f["bands"][0]["terms"].update(bits="+" + f["bands"][0]["terms"]["bits"][1:])),
    )
    big = filter_obj(KEY_A, "terms", "A", "C", ["x-1"], 262_208, 3)
    invalid("v3 invalid: terms m above cap", prof, profile([band("A", "C", [], big, None)]))
    big_names = filter_obj(KEY_A, "names", "A", "C", ["x-1"], 131_072, 3)
    invalid("v3 invalid: names m 131072 above names cap", prof, profile([band("A", "C", [], None, big_names)]))
    small = filter_obj(KEY_A, "terms", "A", "C", ["x-1"], 64, 3)
    small["m"] = 32
    invalid("v3 invalid: m below minimum", prof, profile([band("A", "C", [], small, None)]))
    invalid("v3 invalid: band with no centroids and no filters", prof, profile([band("A", "B", [])]))
    invalid("v3 invalid: bands overlapping", prof, profile([band("A", "C", [cen(1)]), band("C", "D", [cen(2)])]))
    invalid("v3 invalid: band hi below lo", prof, profile([band("C", "A", [cen(1)])]))
    invalid(
        "v3 invalid: centroid wrong length",
        prof,
        profile([band("A", "B", [{"c": b64(bytes(range(7))), "n": 20}])]),
    )
    invalid("v3 invalid: key_id with a dot", prof, mutated(lambda f: f["bands"][0]["terms"].update(key_id="ws.1")))

    rk = {"v": 2, "type": "routing_key", "key_id": "ws-2026-11", "key": b64(KEY_A), "profile_version": 3}
    valid("routing_key valid", rkey, rk)
    valid(
        "routing_key defaults filled",
        rkey,
        {"key_id": "k1", "key": b64(KEY_B), "profile_version": 4},
        {"v": 2, "type": "routing_key", "key_id": "k1", "key": b64(KEY_B), "profile_version": 4},
    )
    invalid("routing_key invalid: 31-byte key", rkey, {**rk, "key": b64(KEY_A[:31])})
    invalid("routing_key invalid: 33-byte key", rkey, {**rk, "key": b64(KEY_A + b"\0")})
    invalid("routing_key invalid: key_id with a dot", rkey, {**rk, "key_id": "ws.1"})
    invalid("routing_key invalid: empty key_id", rkey, {**rk, "key_id": ""})
    invalid("routing_key invalid: profile_version 2", rkey, {**rk, "profile_version": 2})
    invalid("routing_key invalid: extra field", rkey, {**rk, "extra": 1})
    invalid("routing_key invalid: v 3", rkey, {**rk, "v": 3})

    doc = {
        "_comment": [
            "Pins node_profile v3, routing_key, filter keying and Bloom probing across Python, TypeScript and Rust.",
            "Generated by shared/scripts/gen_routing_vectors.py (independent of swarm_contracts.routing).",
            "filter_keys: HMAC-SHA-256(routing_key, 'swarm-routing-filter/v1' 0 kind 0 lo 0 hi).",
            "filters: bits are the Bloom wire bytes (base64url) built with the given m and k from terms under",
            "  filter_key; every term is present, every absent term has at least one unset probe.",
            "cases: a frame, whether the schema accepts it, and the JSON-mode dump of the parsed model.",
        ],
        "filter_keys": filter_keys,
        "filters": filters,
        "cases": cases,
    }
    OUT.write_text(json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT}")


if __name__ == "__main__":
    main()
