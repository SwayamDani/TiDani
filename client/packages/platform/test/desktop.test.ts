import type { NodeControls } from "../src/index";
import { desktopPlatform, type DesktopBridge } from "../src/desktop";

function bridge(dev = true) {
  let signedOut: () => void = () => undefined;
  const node = { status: vi.fn(), openLog: vi.fn() } as unknown as NodeControls;
  const session = {
    access: vi.fn(() => Promise.resolve("a")),
    renew: vi.fn(() => Promise.resolve("b")),
    restore: vi.fn(() => Promise.resolve(true)),
    signIn: vi.fn(() => Promise.resolve()),
    signOut: vi.fn(() => Promise.resolve()),
    onSignedOut: vi.fn((listener: () => void) => {
      signedOut = listener;
      return () => undefined;
    }),
  };
  const openExternal = vi.fn();
  const b: DesktopBridge = { apiUrl: "https://api.example", linkHosts: ["docs.example"], session, node, dev, openExternal };
  return { b, session, node, openExternal, fireSignedOut: () => { signedOut(); } };
}

describe("desktopPlatform", () => {
  it("is the desktop, with the bridge's node and settings", () => {
    const { b, node } = bridge();
    const platform = desktopPlatform(b, () => undefined);
    expect(platform.kind).toBe("desktop");
    expect(platform.apiUrl).toBe("https://api.example");
    expect(platform.linkHosts).toEqual(["docs.example"]);
    expect(platform.node).toBe(node);
  });

  it("offers the log only in development builds", () => {
    const dev = desktopPlatform(bridge(true).b, () => undefined);
    expect(dev.node?.openLog).toBeTypeOf("function");
    const packaged = desktopPlatform(bridge(false).b, () => undefined);
    expect(packaged.node?.openLog).toBeUndefined();
  });

  it("passes the session calls through to the bridge", async () => {
    const { b, session } = bridge();
    const platform = desktopPlatform(b, () => undefined);
    expect(await platform.session.access()).toBe("a");
    expect(await platform.session.renew("old")).toBe("b");
    expect(session.renew).toHaveBeenCalledWith("old");
    expect(await platform.session.restore()).toBe(true);
    await platform.session.signIn({ access: "x", refresh: "y" });
    expect(session.signIn).toHaveBeenCalledWith({ access: "x", refresh: "y" });
    await platform.session.signOut();
    expect(session.signOut).toHaveBeenCalledOnce();
  });

  it("opens links through the bridge", () => {
    const { b, openExternal } = bridge();
    desktopPlatform(b, () => undefined).openExternal("https://docs.example/a");
    expect(openExternal).toHaveBeenCalledWith("https://docs.example/a");
  });

  it("tells the app when main signed out", () => {
    const { b, fireSignedOut } = bridge();
    const onSignedOut = vi.fn();
    desktopPlatform(b, onSignedOut);
    fireSignedOut();
    expect(onSignedOut).toHaveBeenCalledOnce();
  });
});
