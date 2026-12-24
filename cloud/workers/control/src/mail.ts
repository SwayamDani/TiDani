// Email from control (implementation plan P7.5): a message on the `email` Queue, rendered and
// sent by the consumers Worker through Resend. A send never fails the request that asked for
// it, as the server's never did: an outage must not turn into a status code (an enumeration
// side channel for request-otp) or undo a state change.

import type { Mail } from "@swarm/contracts";
import { log } from "./log.ts";

export type { Mail };

/** Queue `mail`; logged, never thrown, if the queue refuses it. */
export async function send(env: Pick<Env, "EMAIL">, mail: Mail): Promise<void> {
  try {
    await env.EMAIL.send(mail);
  } catch (err) {
    log("mail_not_queued", { kind: mail.kind, error_type: err instanceof Error ? err.name : typeof err });
  }
}
