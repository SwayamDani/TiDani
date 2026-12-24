// Each object migrates itself on activation, expand-only (RFC 0001 §14). The version lives
// in a one-row table: Durable Object SQLite refuses `PRAGMA user_version` (SQLITE_AUTH),
// which the RFC had planned around.

/** Run `steps[n]` for every version `n` past the stored one, in one synchronous pass. */
export function migrate(sql: SqlStorage, steps: readonly string[]): void {
  sql.exec("CREATE TABLE IF NOT EXISTS schema_version (one INTEGER PRIMARY KEY CHECK (one = 1), version INTEGER NOT NULL)");
  const current = sql.exec<{ version: number }>("SELECT version FROM schema_version").toArray()[0]?.version ?? 0;
  for (let version = current; version < steps.length; version++) {
    sql.exec(steps[version] ?? "");
    sql.exec(
      "INSERT INTO schema_version (one, version) VALUES (1, ?) ON CONFLICT (one) DO UPDATE SET version = excluded.version",
      version + 1,
    );
  }
}
