import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { lines, review } from "./changes";

test("counts inline and separate tests apart from production", () => {
  const code = "fn f() {}\n// detail\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn works() {}\n}\nfn g() {}";
  expect(lines("src/lib.rs", code)).toEqual({ code: ["fn f() {}", "fn g() {}"], tests: 5 });
  expect(lines("src/x.test.tsx", "it('passes', check);").tests).toBe(1);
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
