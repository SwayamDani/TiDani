// The query Worker (RFC 0001 §4.2): QueryDO's own script (Q4). It serves no HTTP: UserDO,
// in control, reaches its objects over a Durable Object binding.

import { guarded } from "@swarm/telemetry";

export { AdmissionDO } from "./admission.ts";
export { QueryDO } from "./query.ts";

export default guarded("query", {
  fetch(): Response {
    return new Response(null, { status: 404 });
  },
} satisfies ExportedHandler<Env>);
