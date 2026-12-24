#!/usr/bin/env python3
"""Regenerate the hash, Bloom and sizing sections of tests/vectors.json.

This is an independent implementation of the algorithms in the README
(HMAC-SHA-256 truncated, FNV-1a 64, the Bloom wire format), using only the
Python standard library. If the Rust code and this script disagree, one of
them has a bug; neither is the reference, the README is.

    python3 -I scripts/gen_hash_vectors.py

The "tokenize" and "classify" sections are written by hand and reviewed by
hand; this script leaves them untouched.
"""
import hashlib
import hmac
import json
import math
import os
import struct

HERE = os.path.dirname(os.path.abspath(__file__))
PATH = os.path.join(HERE, "..", "tests", "vectors.json")


def keyed_hash(key: bytes, term: str) -> bytes:
    return hmac.new(key, term.encode("utf-8"), hashlib.sha256).digest()[:16]


def fnv1a64(data: bytes) -> int:
    h = 0xCBF29CE484222325
    for b in data:
        h ^= b
        h = (h * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def probes(h: bytes, m: int, k: int):
    h1 = int.from_bytes(h[:8], "big")
    h2 = int.from_bytes(h[8:], "big") | 1
    return [((h1 + i * h2) & 0xFFFFFFFFFFFFFFFF) % m for i in range(k)]


class Bloom:
    def __init__(self, m, k):
        self.m, self.k = m, k
        self.bits = bytearray((m + 7) // 8)

    def insert(self, key, term):
        for i in probes(keyed_hash(key, term), self.m, self.k):
            self.bits[i // 8] |= 1 << (i % 8)

    def contains(self, key, term):
        return all(self.bits[i // 8] & (1 << (i % 8)) for i in probes(keyed_hash(key, term), self.m, self.k))

    def to_bytes(self):
        return bytes([1, self.k]) + struct.pack("<I", self.m) + bytes(self.bits)


def sizing(n, p):
    n = max(n, 1)
    ln2 = math.log(2)
    m = math.ceil(n * -math.log(p) / (ln2 * ln2))
    m = max(m, 64)
    m = math.ceil(m / 8) * 8
    k = min(32, max(1, round(m / n * ln2)))
    return m, k


KEYS = {
    "rfc4231-1": bytes([0x0B] * 20),
    "ascii": b"swarm-test-routing-key",
    "empty": b"",
    "long-100": bytes(range(100)),
}

TERMS = [
    "hello", "world", "getuserbyid", "get_user_by_id", "inv-2029-00418", "john.doe@example.com",
    "strasse", "naïve", "东京", "ไทย", "", "a" * 128, "x86_64", "report.pdf", "😀",
]


def main():
    with open(PATH, encoding="utf-8") as f:
        doc = json.load(f)

    doc["stable_hash64"] = [
        {"input": t, "hash": "%016x" % fnv1a64(t.encode("utf-8"))}
        for t in ["", "a", "foobar", "hello", "getuserbyid", "naïve", "东京", "😀"]
    ]
    doc["keyed_hash"] = [
        {"key_hex": key.hex(), "term": t, "hash": keyed_hash(key, t).hex()}
        for key in KEYS.values()
        for t in TERMS
    ]

    blooms = []
    members = ["hello", "getuserbyid", "inv-2029-00418", "john.doe@example.com", "东京", "report.pdf"]
    probes_out = ["world", "get_user_by_id", "strasse", "ไทย", "x86_64", "😀", "naïve", "inv-2029-00419"]
    for name, key, m, k in [
        ("small", KEYS["ascii"], 256, 7),
        ("odd-bits", KEYS["rfc4231-1"], 101, 3),
        ("one-probe", KEYS["empty"], 64, 1),
        ("wide", KEYS["long-100"], 4096, 10),
    ]:
        b = Bloom(m, k)
        for t in members:
            b.insert(key, t)
        blooms.append({
            "name": name,
            "key_hex": key.hex(),
            "bits": m,
            "hashes": k,
            "inserted": members,
            "serialized_hex": b.to_bytes().hex(),
            "present": members,
            "absent": [t for t in probes_out if not b.contains(key, t)],
            "false_positives_in_probes": [t for t in probes_out if b.contains(key, t)],
        })
    doc["bloom"] = blooms
    doc["bloom_invalid"] = [
        {"name": "empty", "hex": ""},
        {"name": "short header", "hex": "010700"},
        {"name": "unknown version", "hex": "0207" + "40000000" + "00" * 8},
        {"name": "zero hashes", "hex": "0100" + "40000000" + "00" * 8},
        {"name": "33 hashes", "hex": "0121" + "40000000" + "00" * 8},
        {"name": "zero bits", "hex": "0107" + "00000000"},
        {"name": "body too short", "hex": "0107" + "40000000" + "00" * 7},
        {"name": "body too long", "hex": "0107" + "40000000" + "00" * 9},
    ]
    doc["bloom_sizing"] = [
        {"terms": n, "fpr": p, "bits": sizing(n, p)[0], "hashes": sizing(n, p)[1]}
        for n, p in [(0, 0.01), (1, 0.01), (10, 0.01), (430, 0.01), (1000, 0.01), (1000, 0.001), (50000, 0.01), (1000, 0.1)]
    ]

    with open(PATH, "w", encoding="utf-8") as f:
        json.dump(doc, f, ensure_ascii=False, indent=1)
        f.write("\n")


if __name__ == "__main__":
    main()
