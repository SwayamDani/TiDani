import "./styles.css";

import { App, createAppRouter, createClient, signedOutHandler, type AppRouter, type Client } from "@tidani/features";
import { webPlatform } from "@tidani/platform/web";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

const API_URL = import.meta.env.VITE_API_URL ?? "https://api-staging.example.com";
// Comma-separated; none by default, so an answer's links show as text.
const LINK_HOSTS = (import.meta.env.VITE_ALLOWED_LINK_HOSTS ?? "").split(",").map((h) => h.trim().toLowerCase()).filter((h) => h !== "");

let app: { client: Client; router: AppRouter } | null = null;
const client = createClient(webPlatform(API_URL, signedOutHandler(() => app), LINK_HOSTS));
const router = createAppRouter(client);
app = { client, router };

const root = document.getElementById("root");
if (root === null) throw new Error("no #root");
createRoot(root).render(
  <StrictMode>
    <App client={client} router={router} />
  </StrictMode>,
);
