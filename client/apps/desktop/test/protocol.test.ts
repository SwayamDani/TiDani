import { describe, expect, it, vi } from "vitest";

// protocol.ts imports electron for the handler only; these functions never touch it.
vi.mock("electron", () => ({ net: {}, protocol: {} }));

const { contentSecurityPolicy, fileFor, isOurPage } = await import("../electron/protocol");

describe("fileFor", () => {
  const root = "/app/dist";

  it("resolves the files under the root", () => {
    expect(fileFor(root, "/index.html")).toBe("/app/dist/index.html");
    expect(fileFor(root, "/assets/app-1a2b.js")).toBe("/app/dist/assets/app-1a2b.js");
    expect(fileFor(root, "/assets/a/../b.css")).toBe("/app/dist/assets/b.css");
    expect(fileFor(root, "/my%20font.woff2")).toBe("/app/dist/my font.woff2");
    expect(fileFor(root, "/")).toBe("/app/dist/");
  });

  it.each([
    "/../secret.txt",
    "/assets/../../secret.txt",
    "/%2e%2e/secret.txt",
    "/%2E%2E/secret.txt",
    "/assets/%2e%2e/%2e%2e/secret.txt",
    "/..%2fsecret.txt",
    "/%2e%2e%2fsecret.txt",
    "/../dist-evil/index.html",
  ])("refuses %s", (pathname) => {
    expect(fileFor(root, pathname)).toBeNull();
  });

  it("refuses a sibling folder that merely starts with the root's name", () => {
    expect(fileFor(root, "/../dist2/index.html")).toBeNull();
  });

  it("refuses a malformed escape", () => {
    expect(fileFor(root, "/%E0%A4%A")).toBeNull();
  });
});

describe("contentSecurityPolicy", () => {
  const policy = contentSecurityPolicy("https://api.example.com/v1");
  const directive = (name: string) => policy.split("; ").find((d) => d.startsWith(`${name} `));

  it("lets the page reach itself and the API's origin, over http and sockets", () => {
    expect(directive("connect-src")).toBe("connect-src 'self' https://api.example.com wss://api.example.com");
  });

  it("uses a plain websocket for a plain http API", () => {
    expect(contentSecurityPolicy("http://127.0.0.1:8787")).toContain("connect-src 'self' http://127.0.0.1:8787 ws://127.0.0.1:8787");
  });

  it("allows scripts and styles from the app only, and no plugins, frames or base", () => {
    expect(directive("default-src")).toBe("default-src 'self'");
    expect(directive("script-src")).toBe("script-src 'self'");
    expect(directive("style-src")).toBe("style-src 'self'");
    expect(directive("object-src")).toBe("object-src 'none'");
    expect(directive("frame-ancestors")).toBe("frame-ancestors 'none'");
    expect(directive("base-uri")).toBe("base-uri 'none'");
    expect(policy).not.toMatch(/unsafe-(inline|eval)/);
  });

  it("refuses an address that isn't one", () => {
    expect(() => contentSecurityPolicy("not a url")).toThrow();
  });
});

describe("isOurPage", () => {
  // URL.origin is "null" for app://, which once refused the app's own page.
  it("accepts the app's own pages", () => {
    expect(isOurPage("app://tidani/")).toBe(true);
    expect(isOurPage("app://tidani/ask/123?x=1#y")).toBe(true);
  });

  it("refuses everything else", () => {
    for (const url of ["app://evil/", "app://tidani.evil.example/", "app://tidani@evil/", "https://tidani/", "file:///tidani/", "null", ""]) {
      expect(isOurPage(url), url).toBe(false);
    }
  });
});
