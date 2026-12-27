// Review the changes since a base commit. Production and test counts are estimates,
// never a budget. Warn only about copies introduced here, including copies from
// unchanged files. A move or an existing duplicate doesn't require an exception.
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";

function git(...args: string[]) {
  return execFileSync("git", args, { encoding: "utf8", maxBuffer: 32 * 1024 * 1024 });
}

export function source(path: string) {
  return /^(apps|crates|packages)\/.*\.(rs|tsx?|js|css|wgsl|swift|m|c|html)$/.test(path)
    && !/\/(generated|examples|scripts|migrations)\/|^crates\/[^/]+\/build\.rs$|\/(renderer\.js|schema\.ts|machines-schema\.ts)$|\.config\.ts$/.test(path);
}

export function lines(path: string, text: string) {
  const suite = /\/(tests?|testing)\/|[._]tests?\.|\/tests\.rs$|\/timelineFixture\./.test(path);
  const code: string[] = [];
  let tests = 0;
  let indent = -1;
  let literal: { end: string; indent: number } | undefined;
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (!line || line.startsWith("//") || line.startsWith("/*") || line.startsWith("* ")) continue;
    // Rustfmt puts a module or function's closing brace at its attribute's indent.
    const at = literal?.indent ?? raw.indexOf(line);
    if (indent < 0 && path.endsWith(".rs") && line.startsWith("#[")) {
      const all = /^#\[cfg\(all\(([^()]*)\)\)\]/.exec(line);
      if (/^#\[(cfg\(test\)|(?:\w+::)?test(?:\(.*\))?)\]/.test(line) ||
          all?.[1].split(",").some(flag => flag.trim() === "test")) indent = at;
    }
    if (suite || indent >= 0) tests++;
    else code.push(line);
    if (indent < 0) continue;
    // Embedded scripts can contain unindented braces and semicolons.
    if (literal) {
      if (!line.includes(literal.end)) continue;
      literal = undefined;
    } else {
      const start = /(?:^|\W)b?r(#+)"/.exec(line);
      if (start && !line.slice(start.index + start[0].length).includes('"' + start[1])) {
        literal = { end: '"' + start[1], indent: at };
        continue;
      }
    }
    if (at === indent && (/^}/.test(line) || /[;,}]$/.test(line))) indent = -1;
  }
  return { code, tests };
}

// Twelve lines and enough words to avoid reporting piles of braces as copies.
function* blocks(code: string[]) {
  for (let i = 0; i + 12 <= code.length; i++) {
    const block = code.slice(i, i + 12).join("\n");
    if (block.length >= 180 && block.replace(/\W/g, "").length >= 100) yield block;
  }
}

export function review(changed: string[], unchanged: string[], before: (p: string) => string, after: (p: string) => string) {
  let production = 0, tests = 0;
  const delta = new Map<string, number>();
  const first = new Map<string, string>();
  const copies = new Map<string, string>();
  for (const file of changed) {
    for (const sign of [-1, 1]) {
      const { code, tests: count } = lines(file, (sign < 0 ? before : after)(file));
      production += sign * code.length;
      tests += sign * count;
      for (const block of blocks(code)) delta.set(block, (delta.get(block) ?? 0) + sign);
    }
  }
  for (const [block, count] of delta) if (count < 1) delta.delete(block);
  if (delta.size) {
    for (const file of [...changed, ...unchanged]) {
      for (const block of blocks(lines(file, after(file)).code)) {
        if (!delta.has(block)) continue;
        const original = first.get(block);
        if (!original) first.set(block, file);
        else copies.set(original, file);
      }
    }
  }
  return { production, tests, copies };
}

if (import.meta.main) {
  const base = git("rev-parse", "--verify", "--end-of-options", (process.argv[2] || "HEAD") + "^{commit}").trim();
  const list = (...args: string[]) => git(...args).split("\0").filter(source);
  const old = new Set(list("ls-tree", "-rz", "--name-only", base));
  const tracked = list("ls-files", "-z");
  const changed = new Set([...list("diff", "--relative", "--no-renames", "--name-only", "-z", base),
    ...list("ls-files", "--others", "--exclude-standard", "-z")]);
  const result = review([...changed], tracked.filter(path => !changed.has(path)),
    path => old.has(path) ? git("show", base + ":app/" + path) : "",
    path => existsSync(path) ? readFileSync(path, "utf8") : "");
  const signed = (n: number) => n > 0 ? "+" + n : String(n);
  console.log("Estimated net source lines since %s · production %s · tests %s", base.slice(0, 9), signed(result.production), signed(result.tests));
  if (result.production > 500) console.warn("::warning::Over 500 new production lines. Explain the growth and which existing paths this replaces.");
  for (const [a, b] of Array.from(result.copies).slice(0, 8)) {
    console.warn("::warning::Check whether to share the repeated block in %s and %s.", JSON.stringify(a), JSON.stringify(b));
  }
}
