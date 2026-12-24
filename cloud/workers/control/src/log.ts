// One JSON line per event, ids and codes only: never a token, a frame's content or a name.
// The tail Worker applies the telemetry allowlist before anything leaves Cloudflare.

export function log(event: string, fields: Record<string, string | number | boolean> = {}): void {
  console.log(JSON.stringify({ event, ...fields }));
}
