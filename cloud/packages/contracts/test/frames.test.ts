// The generated zod schemas judge every shared frame vector as pydantic does
// (shared/tests/test_frame_vectors.py).

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import type { z } from "zod";
import { nodeProtocolV2, relayProtocolV2 } from "../src/index.ts";
import { SCHEMA_DIR } from "../scripts/generate.ts";

interface Case {
  name: string;
  schema: string;
  frame: unknown;
  valid: boolean;
  parsed?: unknown;
}

const SCHEMAS: Record<string, z.ZodType> = {
  "relay-protocol-v2/server_to_orchestrator": relayProtocolV2.ServerToOrchestratorSchema,
  "relay-protocol-v2/orchestrator_to_server": relayProtocolV2.OrchestratorToServerSchema,
  "node-protocol-v2/server_to_node": nodeProtocolV2.ServerToNodeSchema,
  "node-protocol-v2/node_to_server": nodeProtocolV2.NodeToServerSchema,
  "node-protocol-v2/node_stats": nodeProtocolV2.NodeStatsSchema,
  "node-protocol-v2/node_profile": nodeProtocolV2.NodeProfileSchema,
  "node-protocol-v2/grant_claims": nodeProtocolV2.GrantClaimsSchema,
};

const VECTORS = join(SCHEMA_DIR, "..", "src", "swarm_contracts", "data", "vectors", "frames.json");
const { cases } = JSON.parse(readFileSync(VECTORS, "utf-8")) as { cases: Case[] };

describe("frame vectors", () => {
  it.each(cases.map((c) => [c.name, c] as const))("%s", (_, c) => {
    const schema = SCHEMAS[c.schema];
    if (schema === undefined) throw new Error(`no schema for ${c.schema}`);
    // Through JSON text, as a frame arrives.
    const result = schema.safeParse(JSON.parse(JSON.stringify(c.frame)));
    if (c.valid) {
      expect(result.error).toBeUndefined();
      expect(result.data).toStrictEqual(c.parsed);
    } else {
      expect(result.success).toBe(false);
    }
  });
});
