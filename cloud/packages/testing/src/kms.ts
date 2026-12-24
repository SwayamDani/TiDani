// A fake AWS KMS at `fetch`: Encrypt and Decrypt as the JSON API speaks them, so code under
// test runs its real signer and failover. Each key ARN gets its own AES key; the encryption
// context is bound as associated data, so a decrypt under another context or key fails as
// KMS's does (InvalidCiphertextException). No dependency on node: it runs in workerd too.

type Json = Record<string, unknown>;
type AesKey = Awaited<ReturnType<typeof crypto.subtle.importKey>>;

const encoder = new TextEncoder();

function b64(bytes: Uint8Array): string {
  let s = "";
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s);
}

function unb64(text: string): Uint8Array<ArrayBuffer> {
  return Uint8Array.from(atob(text), (c) => c.charCodeAt(0));
}

/** Sorted, so the same context binds the same however its keys were ordered. */
function contextBytes(context: unknown): Uint8Array<ArrayBuffer> {
  const entries = Object.entries((context ?? {}) as Record<string, string>).sort(([a], [b]) => (a < b ? -1 : 1));
  return encoder.encode(JSON.stringify(entries));
}

export interface FakeKmsCall {
  readonly region: string;
  readonly target: string;
  readonly body: Json;
  readonly headers: Headers;
}

export class FakeKms {
  readonly calls: FakeKmsCall[] = [];
  /** Region → the error type every call there answers with (e.g. "ThrottlingException"). */
  readonly failing = new Map<string, string>();
  /** Regions whose calls fail as a network error would. */
  readonly unreachable = new Set<string>();
  private readonly keys = new Map<string, Promise<AesKey>>();

  /** One AES key per key id (the ARN's last part, so a multi-region key's replicas share it). */
  private key(arn: string): Promise<AesKey> {
    const id = arn.split("/").pop() ?? arn;
    let key = this.keys.get(id);
    if (key === undefined) {
      key = crypto.subtle.importKey("raw", crypto.getRandomValues(new Uint8Array(32)), "AES-GCM", false, ["encrypt", "decrypt"]);
      this.keys.set(id, key);
    }
    return key;
  }

  /** Answers a KMS request; anything else is null, for the caller to pass on. */
  async handle(request: Request): Promise<Response | null> {
    const host = new URL(request.url).hostname;
    const region = /^kms\.([a-z0-9-]+)\.amazonaws\.com$/.exec(host)?.[1];
    if (region === undefined) return null;
    const target = request.headers.get("x-amz-target") ?? "";
    const body = (await request.json()) as Json;
    this.calls.push({ region, target, body, headers: request.headers });
    if (this.unreachable.has(region)) throw new TypeError("Network connection lost.");
    const failing = this.failing.get(region);
    if (failing !== undefined) return this.error(failing, failing === "KMSInternalException" ? 500 : 400);
    if (!(request.headers.get("authorization") ?? "").startsWith("AWS4-HMAC-SHA256 Credential=")) {
      return this.error("UnrecognizedClientException", 400);
    }
    const text = (name: string): string => (typeof body[name] === "string" ? body[name] : "");
    const arn = text("KeyId");
    const aad = contextBytes(body["EncryptionContext"]);
    if (target === "TrentService.Encrypt") {
      const iv = crypto.getRandomValues(new Uint8Array(12));
      const ct = new Uint8Array(await crypto.subtle.encrypt(
        { name: "AES-GCM", iv, additionalData: aad }, await this.key(arn), unb64(text("Plaintext")),
      ));
      const blob = new Uint8Array(iv.length + ct.length);
      blob.set(iv);
      blob.set(ct, iv.length);
      return Response.json({ CiphertextBlob: b64(blob), KeyId: arn });
    }
    if (target === "TrentService.Decrypt") {
      const blob = unb64(text("CiphertextBlob"));
      try {
        const plaintext = await crypto.subtle.decrypt(
          { name: "AES-GCM", iv: blob.subarray(0, 12), additionalData: aad }, await this.key(arn), blob.subarray(12),
        );
        return Response.json({ Plaintext: b64(new Uint8Array(plaintext)), KeyId: arn });
      } catch {
        return this.error("InvalidCiphertextException", 400);
      }
    }
    return this.error("UnknownOperationException", 400);
  }

  /** A fetch that is this fake for KMS hosts and `next` for everything else. */
  fetch(next: typeof fetch = () => Promise.reject(new Error("not KMS"))): typeof fetch {
    return async (input, init) => {
      const request = new Request(input, init);
      return (await this.handle(request.clone())) ?? next(request);
    };
  }

  private error(type: string, status: number): Response {
    return Response.json({ __type: `com.amazonaws.kms#${type}`, message: type }, { status });
  }
}
