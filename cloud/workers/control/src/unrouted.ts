// control's answer to a path no handler serves: 404, marked, so a test can tell it from a
// handler's own 404 (the snapshot's contract test: every operation has a handler).

export const UNROUTED = "X-Swarm-Unrouted";

export const unrouted = (): Response => new Response(null, { status: 404, headers: { [UNROUTED]: "1" } });
