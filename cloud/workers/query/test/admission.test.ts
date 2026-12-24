// AdmissionDO (P6.6): the GPU backend's slots, 3 in all and 2 per org here
// (test/wrangler.test.jsonc), shared fairly between orgs.

import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { type AdmissionDO, LEASE_GRACE_MS } from "../src/admission.ts";

afterEach(() => {
  vi.restoreAllMocks();
});

const backend = () => env.ADMISSION.getByName(`admission:test-${crypto.randomUUID()}`);
const id = () => crypto.randomUUID();
const later = (ms = 60_000) => Date.now() + ms;

/** Whether `p` has settled within a few milliseconds, and with what. */
async function settled<T>(p: Promise<T>): Promise<T | "pending"> {
  return Promise.race([p, new Promise<"pending">((resolve) => setTimeout(() => { resolve("pending"); }, 30))]);
}

describe("admission", () => {
  it("admits at once while there is room, and a question holding a slot again", async () => {
    const a = backend();
    const org = id();
    const sid = id();
    expect(await a.admit(org, sid, later())).toBe("admitted");
    expect(await a.admit(org, sid, later())).toBe("admitted");
    await expect(Promise.resolve(a.admit(id(), sid, later()))).rejects.toThrow("not this question");
  });

  it("holds an org to its own cap while another org's questions still run", async () => {
    const a = backend();
    const [busy, other] = [id(), id()];
    expect(await a.admit(busy, id(), later())).toBe("admitted");
    expect(await a.admit(busy, id(), later())).toBe("admitted");
    const third = a.admit(busy, id(), later());
    expect(await settled(third)).toBe("pending");
    expect(await a.admit(other, id(), later())).toBe("admitted"); // the burst can't starve it
  });

  it("gives a freed slot to the org with the fewest running, then the longest waiting", async () => {
    const a = backend();
    const [x, y, z] = [id(), id(), id()];
    const xs = [id(), id()];
    for (const sid of xs) expect(await a.admit(x, sid, later())).toBe("admitted");
    const y1 = id();
    expect(await a.admit(y, y1, later())).toBe("admitted"); // full: 3 in all
    const xWait = a.admit(x, id(), later()); // x is at its cap anyway
    const yWait = a.admit(y, id(), later());
    const zWait = a.admit(z, id(), later());
    expect(await settled(zWait)).toBe("pending");
    await a.release(y, y1); // y and z have none running: y asked first
    expect(await settled(yWait)).toBe("admitted");
    expect(await settled(zWait)).toBe("pending");
    await a.release(x, xs[0] ?? "");
    expect(await settled(zWait)).toBe("admitted"); // z (0 running) before x (1 running)
    expect(await settled(xWait)).toBe("pending");
  });

  it("tells a question still waiting at its deadline", async () => {
    const a = backend();
    const org = id();
    await a.admit(org, id(), later());
    await a.admit(org, id(), later());
    expect(await a.admit(org, id(), Date.now() + 20)).toBe("deadline");
    expect(await a.admit(id(), id(), Date.now() - 1)).toBe("deadline");
  });

  it("drops a wait given up", async () => {
    const a = backend();
    const org = id();
    const held = [id(), id()];
    for (const sid of held) await a.admit(org, sid, later());
    const sid = id();
    const waiting = a.admit(org, sid, later());
    await a.release(org, sid);
    expect(await settled(waiting)).toBe("deadline");
    await a.release(org, held[0] ?? "");
    expect(await a.admit(org, id(), later())).toBe("admitted");
  });

  it("frees the slot of a question that died without giving it back, once its lease runs out", async () => {
    const a = backend();
    const org = id();
    const start = Date.now();
    await a.admit(org, id(), start + 1_000);
    await a.admit(org, id(), later());
    const waiting = a.admit(org, id(), later());
    expect(await settled(waiting)).toBe("pending");
    await runInDurableObject(a, async (_i: AdmissionDO, s) => {
      expect(await s.storage.getAlarm()).toBe(start + 1_000 + LEASE_GRACE_MS);
    });
    vi.spyOn(Date, "now").mockReturnValue(start + 1_000 + LEASE_GRACE_MS + 1);
    expect(await runDurableObjectAlarm(a)).toBe(true);
    vi.mocked(Date.now).mockRestore();
    expect(await settled(waiting)).toBe("admitted");
  });

  it("keeps its leases in storage, where a restart finds them", async () => {
    const name = `admission:test-${crypto.randomUUID()}`;
    const org = id();
    await env.ADMISSION.getByName(name).admit(org, id(), later());
    await env.ADMISSION.getByName(name).admit(org, id(), later());
    await runInDurableObject(env.ADMISSION.getByName(name), (_i: AdmissionDO, s) => {
      expect(s.storage.sql.exec("SELECT count(*) AS n FROM leases").one()["n"]).toBe(2);
    });
  });

  it("refuses ids that aren't canonical", async () => {
    await expect(Promise.resolve(backend().admit("org", id(), later()))).rejects.toThrow("canonical");
    await expect(Promise.resolve(backend().release(id(), "sid"))).rejects.toThrow("canonical");
  });
});
