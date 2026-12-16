// Script mode's settings in this browser (a view, a split, a zoom, a draft…) were kept under the old app's names
// (`writer.…`, `writer-…`) before script mode was renamed. Each is moved to its own name once, as the page starts,
// unless the new one is already there; run again, nothing moves. TODO.md: delete once no browser has the old names.

const OLD_PREFIXES: [string, string][] = [
  ["writer.", "script."],
  ["writer-", "script-"],
];

export function moveOldStoredNames(storage: Storage | undefined = globalThis.localStorage): void {
  if (storage === undefined) return;
  try {
    const keys = Array.from({ length: storage.length }, (_, at) => storage.key(at)).filter((key): key is string => key !== null);
    for (const key of keys) {
      const prefix = OLD_PREFIXES.find(([old]) => key.startsWith(old));
      if (prefix === undefined) continue;
      const renamed = prefix[1] + key.slice(prefix[0].length);
      const value = storage.getItem(key);
      if (value !== null && storage.getItem(renamed) === null) storage.setItem(renamed, value);
      storage.removeItem(key);
    }
  } catch {
    // Storage that can't be read or written (private mode, full): the settings start fresh.
  }
}
