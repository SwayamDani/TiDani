import { webPlatform } from "../src/web";

describe("webPlatform", () => {
  it("has no node controls, so the local aligner's screens never render on the web", () => {
    const platform = webPlatform("https://api-staging.example.com", () => undefined);
    expect(platform.kind).toBe("web");
    expect(platform.node).toBeNull();
  });

  it("holds only the access token, in memory, and nothing in storage", async () => {
    const platform = webPlatform("https://api-staging.example.com", () => undefined);
    expect(await platform.session.access()).toBeNull();
    // A refresh token handed to it anyway is not kept: the website's is the cloud's cookie.
    await platform.session.signIn({ access: "a", refresh: "r" });
    expect(await platform.session.access()).toBe("a");
    expect(typeof localStorage === "undefined" || localStorage.length === 0).toBe(true);
    await platform.session.signOut();
    expect(await platform.session.access()).toBeNull();
  });
});
