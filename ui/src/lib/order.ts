import type { FileInfo } from "./api";

const names = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

/** Folder parts and the name without its extension: "scan" comes before "scan(1)", whatever the extension. */
function parts(f: FileInfo): string[] {
  const p = f.path.split(/[\\/]/);
  const name = p.pop() ?? "";
  const dot = f.ext ? name.length - f.ext.length - 1 : name.length;
  return [...p, dot > 0 ? name.slice(0, dot) : name];
}

/**
 * Files in the order people count: scan, scan(1), scan(2), scan(10). Windows gives a
 * selection starting with the file clicked last, so the order it comes in means nothing.
 */
export function inNameOrder<T>(list: T[], info: (x: T) => FileInfo): T[] {
  return list
    .map((x) => ({ x, p: parts(info(x)), name: info(x).name }))
    .sort((a, b) => {
      const n = Math.min(a.p.length, b.p.length);
      for (let i = 0; i < n; i++) {
        const c = names.compare(a.p[i], b.p[i]);
        if (c) return c;
      }
      return a.p.length - b.p.length || names.compare(a.name, b.name);
    })
    .map((e) => e.x);
}
