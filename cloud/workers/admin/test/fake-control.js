// control's AdminApi, standing in for it: each method answers with what it was asked.
import { WorkerEntrypoint } from "cloudflare:workers";

export class AdminApi extends WorkerEntrypoint {
  orgs(operator, after) { return { operator, call: "orgs", after }; }
  org(operator, orgId) { return orgId === "00000000-0000-4000-8000-000000000000" ? null : { operator, call: "org", orgId }; }
  account(operator, email) { return { operator, call: "account", email }; }
  authKeys(operator) { return { operator, call: "authKeys" }; }
  rotateAuthKeys(operator) { return { operator, call: "rotateAuthKeys" }; }
  reconcile(operator) { return { operator, call: "reconcile" }; }
  rotateRoutingKey(operator, orgId) { return orgId === "00000000-0000-4000-8000-000000000000" ? null : { operator, call: "rotateRoutingKey", orgId }; }
}

export default { fetch() { return new globalThis.Response(null, { status: 404 }); } };
