// The consumers Worker: queue consumers (see wrangler.jsonc). The query-events queue (P5.5)
// and the email queue (P7.5), told apart by name (each environment's has its prefix).

import { guarded } from "@swarm/telemetry";
import { email } from "./email.ts";
import { queryEvents } from "./query-events.ts";

export default guarded("consumers", {
  fetch(): Response {
    return new Response(null, { status: 404 });
  },
  async queue(batch, env): Promise<void> {
    if (batch.queue.endsWith("-email")) await email(batch, env);
    else await queryEvents(batch, env);
  },
} satisfies ExportedHandler<Env>);
