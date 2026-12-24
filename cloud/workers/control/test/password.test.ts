// Argon2id under workerd (P7.2), and agreement with argon2-cffi's PHC strings.

import { describe, expect, it } from "vitest";
import { hashPassword, needsRehash, PARAMS, verifyPassword } from "../src/password.ts";

// argon2-cffi 25 (the server's), low_level.hash_secret(b"correct horse", b"saltsaltsaltsalt", t=3, m=65536, p=4, 32 bytes):
// PasswordHasher()'s parameters, with a fixed salt.
const CFFI = "$argon2id$v=19$m=65536,t=3,p=4$c2FsdHNhbHRzYWx0c2FsdA$LeZbD3UAKvUcACx9il4XPtXtFiDX3/ScRE4eQjOYNyM";

describe("passwords", () => {
  it("hashes with the OWASP parameters and verifies", () => {
    const started = Date.now();
    const encoded = hashPassword("correct horse");
    expect(encoded).toMatch(new RegExp(`^\\$argon2id\\$v=19\\$m=${String(PARAMS.memoryCost)},t=2,p=1\\$`));
    expect(verifyPassword(encoded, "correct horse")).toBe(true);
    expect(verifyPassword(encoded, "battery staple")).toBe(false);
    expect(needsRehash(encoded)).toBe(false);
    expect(Date.now() - started).toBeLessThan(5_000);
  });

  it("verifies a hash the server's argon2-cffi wrote, and asks for a rehash", () => {
    expect(verifyPassword(CFFI, "correct horse")).toBe(true);
    expect(verifyPassword(CFFI, "wrong")).toBe(false);
    expect(needsRehash(CFFI)).toBe(true);
  });

  it("treats garbage as a mismatch", () => {
    expect(verifyPassword("", "x")).toBe(false);
    expect(verifyPassword("$argon2id$v=19$m=1$broken", "x")).toBe(false);
    expect(verifyPassword("bcrypt$2b$...", "x")).toBe(false);
  });
});
