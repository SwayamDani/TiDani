// Writes src/routes.generated.ts from the API snapshot (cloud/api/openapi.json).
//
//   pnpm routes            rewrite it
//   pnpm routes --check    exit 1 if it is out of date

import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { render, routesFromOpenApi } from "../src/openapi-routes.ts";

const HERE = dirname(fileURLToPath(import.meta.url));
const SNAPSHOT = join(HERE, "..", "..", "..", "api", "openapi.json");
const OUT = join(HERE, "..", "src", "routes.generated.ts");

const text = render(routesFromOpenApi(JSON.parse(readFileSync(SNAPSHOT, "utf-8"))));
if (process.argv.includes("--check")) {
  if (readFileSync(OUT, "utf-8") !== text) {
    console.error("src/routes.generated.ts is out of date: run `pnpm routes`");
    process.exit(1);
  }
} else {
  writeFileSync(OUT, text);
}
