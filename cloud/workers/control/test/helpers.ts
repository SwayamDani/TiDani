// Nodes with device keys, registered in their org's OrgDO, and people's accounts.

import { CONNECT_AUDIENCE, CONNECT_TYPE, encodePublicKey, toBase64Url } from "@swarm/crypto";
import { runInDurableObject } from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { emailIndex } from "../src/directory.ts";

type Frame = Record<string, unknown>;

const utf8 = (text: string) => new TextEncoder().encode(text);

export async function until(predicate: () => boolean | Promise<boolean>, ms = 5_000): Promise<void> {
  const end = Date.now() + ms;
  while (!(await predicate())) {
    if (Date.now() > end) throw new Error("condition never held");
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

/** A node: its id, its device key, and connect tokens signed with it. */
export class FakeNode {
  readonly id = crypto.randomUUID();
  private constructor(readonly org: string, private readonly key: CryptoKeyPair, readonly publicKey: string) {}

  /** A node in `org`. Each test uses an org of its own: objects outlive a test. */
  static async create(org: string): Promise<FakeNode> {
    const key = (await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"])) as CryptoKeyPair;
    const raw = new Uint8Array((await crypto.subtle.exportKey("raw", key.publicKey)) as ArrayBuffer);
    return new FakeNode(org, key, encodePublicKey(raw));
  }

  async token(overrides: Frame = {}): Promise<string> {
    const now = Math.floor(Date.now() / 1000);
    const claims = { aud: CONNECT_AUDIENCE, sub: this.id, org: this.org, jti: crypto.randomUUID().replace(/-/g, ""), iat: now, exp: now + 60, ...overrides };
    const h = toBase64Url(utf8(JSON.stringify({ alg: "EdDSA", typ: CONNECT_TYPE })));
    const p = toBase64Url(utf8(JSON.stringify(claims)));
    const signature = await crypto.subtle.sign("Ed25519", this.key.privateKey, utf8(`${h}.${p}`));
    return `${h}.${p}.${toBase64Url(new Uint8Array(signature))}`;
  }

  /** Dial the control Worker as the gateway forwards a connect. */
  async connect(token: string, org = this.org): Promise<Response> {
    return exports.default.fetch("https://control.internal/relay/aligner", {
      headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": token, "X-Swarm-Org": org, "X-Swarm-Node": this.id },
    });
  }
}

/** The far end of an accepted node socket, collecting what it is sent. */
export function opened(response: Response): { ws: WebSocket; received: Frame[]; closed: { code: number } | null } {
  const ws = response.webSocket;
  if (ws === null) throw new Error(`not upgraded: ${String(response.status)}`);
  const end = { ws, received: [] as Frame[], closed: null as { code: number } | null };
  ws.accept();
  ws.addEventListener("message", (e) => end.received.push(JSON.parse(e.data as string) as Frame));
  ws.addEventListener("close", (e) => (end.closed = { code: e.code }));
  return end;
}

/**
 * A node registered in its org's OrgDO (made if it isn't): its owner a member, the node active
 * with its device key, as /aligner/register leaves it. Connecting it is the test's to do.
 */
export async function registeredNode(orgId: string, options: { floor?: string } = {}): Promise<FakeNode> {
  const org = env.ORG.getByName(`org:${orgId}`);
  try {
    await org.create(orgId, { name: "test", ownerUserId: crypto.randomUUID() });
  } catch {
    // made already, with another owner: the node's own owner is enough
  }
  const node = await FakeNode.create(orgId);
  const owner = crypto.randomUUID();
  await runInDurableObject(org, (_i: unknown, s) => {
    s.storage.sql.exec("INSERT INTO members (user_id, role, clearance, created_at) VALUES (?, 'user', 'A', 0)", owner);
    s.storage.sql.exec(
      "INSERT INTO nodes (id, name, owner_user_id, scope, floor, status, device_public_key, created_at) VALUES (?, ?, ?, 'company', ?, 'active', ?, 0)",
      node.id, `node-${node.id.slice(0, 8)}`, owner, options.floor ?? "A", node.publicKey,
    );
  });
  return node;
}

/** A person's account as sign-up leaves it, in the directory and on AccountDO, at epoch 0: an admin write checks it. */
export async function account(userId: string, email = `${userId}@x.test`): Promise<void> {
  const bidx = await emailIndex(env, email);
  await env.ACCOUNT.getByName(`acct:${userId}`).create(userId, { email, emailBidx: bidx, provider: "password" });
  await env.DIRECTORY.prepare("INSERT INTO account_index (email_bidx, user_id, jurisdiction, created_at) VALUES (?, ?, 'default', 0) ON CONFLICT DO NOTHING")
    .bind(bidx, userId).run();
}
