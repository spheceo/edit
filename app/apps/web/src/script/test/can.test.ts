import { expect, test } from "vitest";
import { CAN, grantsOf } from "../can";

test("offers only what was granted; admins everything, bodycam compilations included", () => {
  const scripter = grantsOf(["use", CAN.interrogationCompilation, "cloud"], false);
  expect(scripter.singleKinds).toEqual([]);
  expect(scripter.compilationKinds).toEqual(["interrogation"]);
  expect(scripter.shares).toBe(true);
  const admin = grantsOf([], true);
  expect(admin.singleKinds).toEqual(["interrogation", "foia", "courtroom"]);
  expect(admin.compilationKinds).toEqual(["interrogation", "foia", "courtroom"]);
});
