// Twins of display_source and result_match in swarm_contracts/retrieve.py, pinned by
// shared/src/swarm_contracts/data/vectors/sources.json.

const WINDOWS_DRIVE = /^[A-Za-z]:[\\/]/;
const SEPARATORS = /[\\/]+/;
// Folders whose child is a user's home folder, by convention.
const HOME_PARENTS: ReadonlySet<string> = new Set(["home", "Users", "users"]);

function isAbsolute(source: string): boolean {
  return source.startsWith("/") || source.startsWith("\\") || WINDOWS_DRIVE.test(source);
}

function components(path: string): string[] {
  return path.split(SEPARATORS).filter((p) => p !== "");
}

/** `root` (components, no drive) is the filesystem root, a home folder, or a folder above one. */
function isHomeOrAbove(root: readonly string[]): boolean {
  if (root.length === 0) return true;
  const first = root[0] as string;
  if (root.length === 1) return HOME_PARENTS.has(first) || first === "root";
  return root.length === 2 && HOME_PARENTS.has(first);
}

/** `display_source` in swarm_contracts/retrieve.py: what the cloud keeps of a result's `source`. */
export function displaySource(source: string, relPath?: string | null): string {
  if (!isAbsolute(source)) return source;
  let parts = components(source);
  if (WINDOWS_DRIVE.test(source)) parts = parts.slice(1);
  const rel = components(relPath ?? "");
  if (rel.length > 0 && rel.length <= parts.length && parts.slice(parts.length - rel.length).every((p, i) => p === rel[i])) {
    const root = parts.slice(0, parts.length - rel.length);
    return [isHomeOrAbove(root) ? "~" : (root[root.length - 1] as string), ...rel].join("/");
  }
  return parts[parts.length - 1] ?? "unknown";
}

/** `result_match` in swarm_contracts/retrieve.py: `metadata.match` if it is "match" or "weak", else null. */
export function resultMatch(metadata: Readonly<Record<string, unknown>>): "match" | "weak" | null {
  const value = metadata["match"];
  return value === "match" || value === "weak" ? value : null;
}
