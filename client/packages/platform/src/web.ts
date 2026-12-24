// The website's platform: the access token in this tab's memory, the refresh token in the
// cloud's HttpOnly cookie (never readable here), refreshes serialised across tabs by a Web
// Lock, and no node.

import { webLock, webSession } from "@tidani/api";

import type { Platform } from "./index";

export function webPlatform(apiUrl: string, onSignedOut: () => void, linkHosts: readonly string[] = []): Platform {
  return {
    kind: "web",
    apiUrl,
    session: webSession({ baseUrl: apiUrl, lock: webLock(), onSignedOut }),
    node: null,
    linkHosts,
    openExternal: (url) => {
      window.open(url, "_blank", "noopener,noreferrer");
    },
  };
}
