import { expect, test } from "bun:test";

import { formatOf, style } from "../../src/writer/formats.ts";

test("reads the style from the title", () => {
  expect(style("When Cops Realize")).toBe("when");
  expect(style('"When" a Cop Lies')).toBe("when");
  expect(style("Whenever it rains")).toBe("hidden");
  expect(style("12-Year-Old Realizes Police Know")).toBe("hidden");
});

test("formatOf keeps kind, compilation and style flags", () => {
  expect(formatOf("foia", true, "When Cops")).toEqual({ kind: "foia", compilation: true, style: "when", taught: false });
  expect(formatOf("courtroom", false, "A case", true)).toEqual({ kind: "interrogation", compilation: false, style: "hidden", taught: true });
});
