// P2.4: the gateway against the API snapshot (cloud/api/openapi.json). For every operation it
// publishes: the request reaches control unchanged, control's answer reaches the client
// unchanged, and a forged token is refused at the edge exactly where the operation reads one.
// The few the gateway answers itself (the key sets, a voice prompt) are tested on their own.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import spec from "../../../api/openapi.json";
import worker from "../src/index.ts";
import { routesFromOpenApi } from "../src/openapi-routes.ts";
import { ROUTES } from "../src/routes.generated.ts";
import { account, fakeControl, testEnv } from "./helpers.ts";

/** Answered by the gateway itself, never handed to control. */
const AT_THE_EDGE = new Set(["GET /.well-known/swarm-auth-keys", "GET /.well-known/swarm-grant-keys", "POST /relay/transcribe"]);

interface Parameter { name: string; in: string; required?: boolean }
interface Operation { parameters?: Parameter[]; requestBody?: unknown }

const FORGED = "eyJhbGciOiJFZERTQSIsImtpZCI6ImFrLXRlc3QifQ.eyJzdWIiOiJ4In0.AAAA";
const authenticated = new Set(ROUTES.authenticated.map(([m, t]) => `${m} ${t}`));

const operations: { method: string; template: string; op: Operation }[] = [];
for (const [template, item] of Object.entries(spec.paths as Record<string, Record<string, Operation>>)) {
  for (const [method, op] of Object.entries(item)) operations.push({ method: method.toUpperCase(), template, op });
}

function concrete(template: string, op: Operation): string {
  const path = template.replace(/\{([^}]+)\}/g, (_, name: string) => `sample-${name}`);
  const query = new URLSearchParams();
  for (const p of op.parameters ?? []) if (p.in === "query" && p.required === true) query.set(p.name, `q-${p.name}`);
  const search = query.toString();
  return search === "" ? path : `${path}?${search}`;
}

let address = 0;
function request(method: string, path: string, op: Operation, token?: string): Request {
  const headers: Record<string, string> = { "CF-Connecting-IP": `192.0.2.${String(++address % 250)}` };
  if (token !== undefined) headers["Authorization"] = `Bearer ${token}`;
  const hasBody = op.requestBody !== undefined;
  if (hasBody) headers["Content-Type"] = "application/json";
  return new Request(`https://api.swarm.test${path}`, { method, headers, ...(hasBody ? { body: '{"probe":true}' } : {}) });
}

beforeEach(async () => {
  await account();
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("routes.generated.ts", () => {
  it("is the snapshot's: run `pnpm routes` after the API changes", () => {
    expect(routesFromOpenApi(spec)).toEqual(ROUTES);
  });

  it("covers every operation the snapshot has", () => {
    expect(ROUTES.authenticated.length + ROUTES.public.length).toBe(operations.length);
    expect(ROUTES.authenticated.length).toBeGreaterThan(0);
  });
});

describe("every operation in the snapshot", () => {
  for (const { method, template, op } of operations) {
    const path = concrete(template, op);
    const reads = authenticated.has(`${method} ${template}`);
    if (AT_THE_EDGE.has(`${method} ${template}`)) continue;

    it(`${method} ${template}: passes through unchanged`, async () => {
      const control = await fakeControl();
      control.respond = () => Response.json({ op: `${method} ${template}` }, { status: 207, headers: { "X-Op": "echo" } });
      const response = await worker.fetch(request(method, path, op, reads ? await control.token() : undefined), testEnv(control));

      expect(response.status).toBe(207);
      expect(response.headers.get("X-Op")).toBe("echo");
      expect(await response.json()).toEqual({ op: `${method} ${template}` });
      expect(control.seen).toHaveLength(1);
      const [seen] = control.seen;
      expect(seen?.method).toBe(method);
      expect(`${seen?.url.pathname ?? ""}${seen?.url.search ?? ""}`).toBe(path);
      expect(seen?.body).toBe(op.requestBody === undefined || method === "GET" ? "" : '{"probe":true}');
    });

    it(`${method} ${template}: ${reads ? "refuses" : "leaves to control"} a forged token`, async () => {
      const control = await fakeControl();
      const response = await worker.fetch(request(method, path, op, FORGED), testEnv(control));
      if (reads) {
        expect(response.status).toBe(401);
        expect(await response.json()).toEqual({ detail: "Invalid or malformed token" });
        expect(control.seen).toHaveLength(0);
      } else {
        expect(response.status).toBe(200);
        expect(control.seen).toHaveLength(1);
      }
    });
  }
});

describe("POST /billing/stripe/webhook", () => {
  // Stripe signs the body's exact bytes: whatever reaches control must be them, untouched, with
  // its Stripe-Signature, and no token check or CORS in the way (server to server, no Origin).
  it("reaches control with the raw body and the Stripe-Signature header, unauthenticated", async () => {
    const control = await fakeControl();
    control.respond = () => Response.json({ received: true });
    const raw = '{\n  "id": "evt_1",   "object":"event", "type": "invoice.paid", "note": "café \\u00e9 ✓"\n}\n';
    const response = await worker.fetch(new Request("https://api.swarm.test/billing/stripe/webhook", {
      method: "POST",
      headers: {
        "Content-Type": "application/json; charset=utf-8", "Stripe-Signature": "t=1700000000,v1=abc,v0=def",
        "User-Agent": "Stripe/1.0 (+https://stripe.com/docs/webhooks)", "CF-Connecting-IP": "192.0.2.77",
        // A bearer here is not the gateway's to judge: the route reads none.
        Authorization: `Bearer ${FORGED}`,
      },
      body: raw,
    }), testEnv(control));

    expect(response.status).toBe(200);
    expect(await response.json()).toEqual({ received: true });
    expect(control.seen).toHaveLength(1);
    const [seen] = control.seen;
    expect(seen?.url.pathname).toBe("/billing/stripe/webhook");
    expect(seen?.body).toBe(raw);
    expect(seen?.headers.get("Stripe-Signature")).toBe("t=1700000000,v1=abc,v0=def");
    expect(seen?.headers.get("Content-Type")).toBe("application/json; charset=utf-8");
    expect(seen?.headers.get("X-Swarm-User")).toBeNull();
    expect(response.headers.get("Access-Control-Allow-Origin")).toBeNull();
  });
});
