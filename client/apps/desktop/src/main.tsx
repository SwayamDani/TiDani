import "./styles.css";

import { App, createAppRouter, createClient, signedOutHandler, type AppRouter, type Client } from "@tidani/features";
import { desktopPlatform, type DesktopBridge } from "@tidani/platform/desktop";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

declare global {
  interface Window {
    /** Put there by the preload script (electron/preload.ts). */
    readonly tidani: DesktopBridge;
  }
}

let app: { client: Client; router: AppRouter } | null = null;
const client = createClient(desktopPlatform(window.tidani, signedOutHandler(() => app)));
const router = createAppRouter(client);
app = { client, router };

const root = document.getElementById("root");
if (root === null) throw new Error("no #root");
createRoot(root).render(
  <StrictMode>
    <App client={client} router={router} />
  </StrictMode>,
);
