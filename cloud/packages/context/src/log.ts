// A log line: a static event name and fields that are ids, counts, durations, codes or names
// from a closed set (orchestrator/src/telemetry/policy.py LOG_FIELDS). Never a prompt, a
// chunk, a query, SQL or an answer.

export type LogFields = Readonly<Record<string, string | number | boolean>>;

export function log(event: string, fields: LogFields = {}): void {
  console.log(JSON.stringify({ event, ...fields }));
}
