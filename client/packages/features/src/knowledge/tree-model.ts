// A folder's flat file list as nested folders, to browse one level at a time.

import type { IndexedFile } from "./local-aligner";

export interface FolderNode {
  readonly name: string;
  /** Path of this folder under the shared one; "" for the shared folder itself. */
  readonly path: string;
  readonly folders: readonly FolderNode[];
  readonly files: readonly (IndexedFile & { readonly name: string })[];
}

interface Builder {
  name: string;
  path: string;
  folders: Map<string, Builder>;
  files: (IndexedFile & { name: string })[];
}

export function buildTree(files: readonly IndexedFile[]): FolderNode {
  const root: Builder = { name: "", path: "", folders: new Map(), files: [] };
  for (const file of files) {
    const parts = file.rel.split("/").filter((part) => part !== "");
    const name = parts.pop();
    if (name === undefined) continue;
    let at = root;
    for (const part of parts) {
      let next = at.folders.get(part);
      if (next === undefined) {
        next = { name: part, path: at.path === "" ? part : `${at.path}/${part}`, folders: new Map(), files: [] };
        at.folders.set(part, next);
      }
      at = next;
    }
    at.files.push({ ...file, name });
  }
  return freeze(root);
}

function freeze(b: Builder): FolderNode {
  const byName = (x: { name: string }, y: { name: string }) => x.name.localeCompare(y.name);
  return {
    name: b.name,
    path: b.path,
    folders: [...b.folders.values()].map(freeze).sort(byName),
    files: [...b.files].sort(byName),
  };
}
