import { describe, expect, it, vi } from "vitest";

const shell = vi.hoisted(() => ({ openPath: vi.fn(), showItemInFolder: vi.fn() }));
vi.mock("electron", () => ({ BrowserWindow: {}, dialog: {}, ipcMain: {}, shell }));
// ipc.ts imports the agent client for its types and watcher; nothing here calls it.
vi.mock("../electron/agent", () => ({ Agent: function Agent() { return undefined; }, watchStatus: () => undefined }));

const { devFlag, externalUrl, openLog } = await import("../electron/ipc");

describe("externalUrl", () => {
  it("passes an https address, normalised", () => {
    expect(externalUrl("https://example.com")).toBe("https://example.com/");
    expect(externalUrl("https://accounts.google.com/o/oauth2/v2/auth?x=1#y")).toBe("https://accounts.google.com/o/oauth2/v2/auth?x=1#y");
    expect(externalUrl("HTTPS://Example.com/a")).toBe("https://example.com/a");
  });

  it.each([
    "javascript:alert(1)",
    "file:///etc/passwd",
    "http://example.com",
    "data:text/html,<script>1</script>",
    "app://tidani/",
    "ftp://example.com",
    "example.com",
    "//example.com",
    "",
    "not a url",
    " javascript:alert(1)",
  ])("refuses %j", (value) => {
    expect(externalUrl(value)).toBeNull();
  });

  it.each([undefined, null, 5, {}, ["https://example.com"]])("refuses a non-string %j", (value) => {
    expect(externalUrl(value)).toBeNull();
  });
});

describe("devFlag", () => {
  it("is on for a development build and off for a packaged one", () => {
    expect(devFlag(false)).toBe("1");
    expect(devFlag(true)).toBe("0");
  });
});

describe("openLog", () => {
  it("opens the log in the system's viewer", async () => {
    shell.openPath.mockResolvedValueOnce("");
    await openLog("/home/ana/.swarm/logs/aligner.log");
    expect(shell.openPath).toHaveBeenCalledWith("/home/ana/.swarm/logs/aligner.log");
    expect(shell.showItemInFolder).not.toHaveBeenCalled();
  });

  it("shows the file in its folder when nothing opens it", async () => {
    shell.openPath.mockResolvedValueOnce("No application knows how to open it.");
    await openLog("/home/ana/.swarm/logs/aligner.log");
    expect(shell.showItemInFolder).toHaveBeenCalledWith("/home/ana/.swarm/logs/aligner.log");
  });
});
