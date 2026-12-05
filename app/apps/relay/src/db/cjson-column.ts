import { customType } from "drizzle-orm/sqlite-core";

import { stringify } from "./cjson";

/**
 * A Convex field that isn't a plain scalar, as Drizzle reads and writes it:
 * Convex-JSON text in the column (cjson.ts: every number a float64, as Convex
 * keeps a JavaScript number), the value itself in code.
 */
export const cjson = <T = unknown>(name: string) =>
  customType<{ data: T; driverData: string }>({
    dataType: () => "text",
    toDriver: (value) => stringify(value),
    fromDriver: (value) => JSON.parse(value) as T,
  })(name);
