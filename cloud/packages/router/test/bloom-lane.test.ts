// The bloom lane reads only filters at or below the asker's level on the node (RFC 0001 §10.4).

import { type Clearance, parseClearance } from "@swarm/contracts";
import { describe, expect, it } from "vitest";
import { bloomLane, type FilterRef, type Lane, type LaneCandidate, type Probe } from "../src/index.ts";

const enc = new TextEncoder(), dec = new TextDecoder();
const c = (level: string): Clearance => parseClearance(level);

/** A set-based filter: its bits are the UTF-8 of a JSON list of terms. */
const filter = (kind: Lane, lo: string, hi: string, terms: string[], overrides: Partial<FilterRef> = {}): FilterRef => ({
  kind, lo: c(lo), hi: c(hi), keyId: "k1", tokenizerVersion: 1, bits: enc.encode(JSON.stringify(terms)), ...overrides,
});

/** A probe that records every band it was asked for the key of, and every filter it was handed. */
function spy(keyId = "k1", tokenizerVersion = 1) {
  const keys: string[] = [], handed: string[] = [];
  let contained = 0;
  const probe: Probe = {
    keyId, tokenizerVersion,
    filterKey: (kind, lo, hi) => {
      keys.push(`${kind}|${lo}|${hi}`);
      return enc.encode(`${kind}|${lo}|${hi}`);
    },
    contains: (bits, _key, term) => {
      contained++;
      handed.push(dec.decode(bits));
      return (JSON.parse(dec.decode(bits)) as string[]).includes(term);
    },
  };
  return { probe, keys, handed, calls: () => contained };
}

const cand = (nodeId: string, level: string, filters: FilterRef[]): LaneCandidate => ({ nodeId, level: c(level), filters });

describe("level isolation", () => {
  it("never reads a terms filter above the level, and never hands it to the probe", () => {
    const s = spy();
    const secret = filter("terms", "M", "ZZ", ["ACME-42"]);
    expect(bloomLane([cand("n", "C", [secret])], ["ACME-42"], [], s.probe).size).toBe(0);
    expect(s.keys).toEqual([]);
    expect(s.handed).toEqual([]);
  });

  it("never reads a names filter above the level", () => {
    const s = spy();
    expect(bloomLane([cand("n", "C", [filter("names", "M", "ZZ", ["plan.pdf"])])], [], ["plan.pdf"], s.probe).size).toBe(0);
    expect(s.keys).toEqual([]);
    expect(s.calls()).toBe(0);
  });

  it("does not read a band whose lo is readable but whose hi is above the level", () => {
    const s = spy();
    const straddling = filter("terms", "A", "F", ["ACME-42"]);
    expect(bloomLane([cand("n", "C", [straddling])], ["ACME-42"], [], s.probe).size).toBe(0);
    expect(s.keys).toEqual([]);
    expect(s.handed).toEqual([]);
  });

  it("reads a band whose hi is exactly the level", () => {
    const s = spy();
    const hit = bloomLane([cand("n", "C", [filter("terms", "A", "C", ["x"])])], ["x"], [], s.probe);
    expect(hit.get("n")).toBe("terms");
    expect(s.keys).toEqual(["terms|A|C"]);
  });

  it("reads each node at its own level", () => {
    const f = filter("terms", "D", "F", ["x"]);
    const s = spy();
    const hit = bloomLane([cand("low", "C", [f]), cand("high", "F", [f])], ["x"], [], s.probe);
    expect([...hit.keys()]).toEqual(["high"]);
  });
});

describe("matching", () => {
  it("needs every gate term, which may sit in different readable bands", () => {
    const s = spy();
    const filters = [filter("terms", "A", "B", ["alpha"]), filter("terms", "C", "D", ["beta"])];
    expect(bloomLane([cand("n", "D", filters)], ["alpha", "beta"], [], s.probe).get("n")).toBe("terms");
    expect(bloomLane([cand("n", "D", filters)], ["alpha", "gamma"], [], s.probe).size).toBe(0);
  });

  it("does not match when one term sits only above the level", () => {
    const filters = [filter("terms", "A", "B", ["alpha"]), filter("terms", "M", "ZZ", ["beta"])];
    expect(bloomLane([cand("n", "D", filters)], ["alpha", "beta"], [], spy().probe).size).toBe(0);
  });

  it("stops probing a node's terms at the first one missing", () => {
    const s = spy();
    bloomLane([cand("n", "D", [filter("terms", "A", "B", ["alpha"])])], ["nope", "alpha", "alpha"], [], s.probe);
    expect(s.calls()).toBe(1);
  });

  it("matches a name when any probe is held in any readable names filter", () => {
    const filters = [filter("names", "A", "B", ["a.pdf"]), filter("names", "C", "D", ["b.pdf"])];
    expect(bloomLane([cand("n", "D", filters)], [], ["zzz", "b.pdf"], spy().probe).get("n")).toBe("names");
    expect(bloomLane([cand("n", "D", filters)], [], ["zzz"], spy().probe).size).toBe(0);
  });

  it("does not look for terms in a names filter, or names in a terms filter", () => {
    expect(bloomLane([cand("n", "D", [filter("names", "A", "B", ["x"])])], ["x"], [], spy().probe).size).toBe(0);
    expect(bloomLane([cand("n", "D", [filter("terms", "A", "B", ["x"])])], [], ["x"], spy().probe).size).toBe(0);
  });

  it("calls a node matching both lanes a terms match", () => {
    const filters = [filter("terms", "A", "B", ["x"]), filter("names", "A", "B", ["y"])];
    expect(bloomLane([cand("n", "D", filters)], ["x"], ["y"], spy().probe).get("n")).toBe("terms");
  });

  it("makes no probe call at all with no terms and no names", () => {
    const s = spy();
    expect(bloomLane([cand("n", "D", [filter("terms", "A", "B", ["x"])])], [], [], s.probe).size).toBe(0);
    expect(s.keys).toEqual([]);
    expect(s.calls()).toBe(0);
  });
});

describe("key and tokenizer", () => {
  it("ignores a filter of another key, without handing it to the probe", () => {
    const s = spy();
    const old = filter("terms", "A", "B", ["x"], { keyId: "k0" });
    expect(bloomLane([cand("n", "D", [old])], ["x"], [], s.probe).size).toBe(0);
    expect(s.keys).toEqual([]);
    expect(s.handed).toEqual([]);
  });

  it("ignores a filter of another tokenizer version", () => {
    const s = spy();
    const old = filter("names", "A", "B", ["x"], { tokenizerVersion: 2 });
    expect(bloomLane([cand("n", "D", [old])], [], ["x"], s.probe).size).toBe(0);
    expect(s.keys).toEqual([]);
    expect(s.calls()).toBe(0);
  });
});
