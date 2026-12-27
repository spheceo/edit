import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { lines, review, source } from "./changes";

test("the script builder ships in the app, Cargo build scripts do not", () => {
  expect(source("crates/edit-server/src/script/build.rs")).toBe(true);
  expect(source("crates/edit-server/build.rs")).toBe(false);
});

test("counts inline and separate tests apart from production", () => {
  const code = "fn f() {}\n// detail\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn works() {}\n}\nfn g() {}";
  expect(lines("src/lib.rs", code)).toEqual({ code: ["fn f() {}", "fn g() {}"], tests: 5 });
  expect(lines("src/x.test.tsx", "it('passes', check);").tests).toBe(1);
});

test("Rust fixture bodies, platform-specific tests and test-only fields stay out of production", () => {
  const module = [
    "#[cfg(all(unix, test))]", "mod fixtures {", '    const FAKE: &str = r#"',
    "echo hello;", "}", '"#;', "    fn launch() {}", "}", "fn start() {}",
  ].join("\n");
  expect(lines("src/lib.rs", module).code).toEqual(["fn start() {}"]);
  const fields = "struct Driver {\n    #[cfg(test)]\n    fake: bool,\n    real: bool,\n}";
  expect(lines("src/lib.rs", fields).code).toEqual(["struct Driver {", "real: bool,", "}"]);
  expect(lines("src/lib.rs", "#[cfg(not(test))]\nfn run() {}").tests).toBe(0);
});

test("reports a new copy, leaving existing copies and moves alone", () => {
  const block = Array.from({ length: 12 }, (_, i) => "applySharedRule(" + i + ");").join("\n");
  const original = () => block;
  expect(review(["b"], ["a"], () => "", original).copies.get("b")).toBe("a");
  expect(review(["b"], ["a"], original, original).copies.size).toBe(0);
  expect(review(["a","b"], [], p => p === "a" ? block : "", p => p === "b" ? block : "").copies.size).toBe(0);
});

test("the shared chat and job infrastructure stays independent of the workspaces", () => {
  const source = (path: string) => readFileSync(path, "utf8");
  for (const file of ["chatFiles.ts", "chatQuotes.ts", "sentNow.ts", "chatScroll.ts", "teamApi.ts", "followUps.ts"]) {
    expect(source("apps/web/src/lib/" + file), file + " should receive workspace behaviour from the chat adapter")
      .not.toMatch(/from ["'][^"']*\/(?:ideas|thumbnails|script|components\/AgentPanel)\b/);
  }
  for (const file of ["jobs.rs", "failure.rs", "run_lease.rs", "provider_process.rs", "chat_queue.rs", "team_chat.rs", "review_notes.rs", "team_pictures.rs"]) {
    expect(source("crates/edit-server/src/" + file), file + " should receive workspace behaviour from its caller")
      .not.toMatch(/crate::(?:ideas|thumbnails|script|agent)\b/);
  }
});
