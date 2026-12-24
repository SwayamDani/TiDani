// Passwords and one-time codes, hashed with Argon2id in WASM (RFC 0001 §9.1): m = 19 MiB,
// t = 2, p = 1, the OWASP minimum, which fits an isolate's 128 MB. Hashes are PHC strings
// (`$argon2id$v=19$m=…,t=…,p=…$salt$hash`), the format argon2-cffi writes, so a hash with
// other parameters still verifies and is rehashed on the next sign-in (needsRehash).
//
// Workers refuse WASM compiled at run time, so the module is imported, compiled at deploy.

import Argon2, { Argon2Type, Argon2Version } from "@phi-ag/argon2";
// A WebAssembly.Module under wrangler (CompiledWasm), as @cloudflare/workers-types declares *.wasm.
import wasm from "@phi-ag/argon2/argon2.wasm";

export const PARAMS = { memoryCost: 19 * 1024, timeCost: 2, parallelism: 1 } as const;

let argon2: Argon2 | null = null;

function instance(): Argon2 {
  argon2 ??= new Argon2(new WebAssembly.Instance(wasm));
  return argon2;
}

export function hashPassword(password: string): string {
  return instance().hash(password, {
    ...PARAMS, hashLength: 32, type: Argon2Type.Argon2id, version: Argon2Version.Version13,
  }).encoded;
}

/** Whether `password` matches `encoded`. A hash that can't be read is a mismatch, never a throw. */
export function verifyPassword(encoded: string, password: string): boolean {
  if (!encoded.startsWith("$argon2")) return false;
  return instance().tryVerify(encoded, password).success;
}

/** Whether `encoded` was made with other parameters than {@link PARAMS} (or another variant). */
export function needsRehash(encoded: string): boolean {
  const m = /^\$argon2id\$v=19\$m=(\d+),t=(\d+),p=(\d+)\$/.exec(encoded);
  return m === null || Number(m[1]) !== PARAMS.memoryCost || Number(m[2]) !== PARAMS.timeCost || Number(m[3]) !== PARAMS.parallelism;
}
