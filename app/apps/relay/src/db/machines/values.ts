import { ArgsError } from "../port-kit";

/**
 * Convex's argument validators (`v` of convex/values) for the Machines object's ports: a function's arguments are
 * checked before it runs, as Convex checks them, and refused the same way (`ArgsError`, Convex's
 * ArgumentValidationError): a missing field, a wrong type, a literal not in the union, and any field an object
 * doesn't name (the arguments' own object included).
 */

export type Validator = { check(value: unknown): boolean; optional: boolean };

const make = (check: (value: unknown) => boolean): Validator => ({ check, optional: false });

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

function fits(fields: Record<string, Validator>, value: unknown): boolean {
  if (!isObject(value)) return false;
  for (const key of Object.keys(value)) if (!Object.hasOwn(fields, key) && value[key] !== undefined) return false;
  for (const [key, validator] of Object.entries(fields)) {
    const item = value[key];
    if (item === undefined) {
      if (!validator.optional) return false;
      continue;
    }
    if (!validator.check(item)) return false;
  }
  return true;
}

export const v = {
  string: () => make((value) => typeof value === "string"),
  number: () => make((value) => typeof value === "number"),
  boolean: () => make((value) => typeof value === "boolean"),
  literal: (literal: string) => make((value) => value === literal),
  union: (...options: Validator[]) => make((value) => options.some((option) => option.check(value))),
  array: (item: Validator) => make((value) => Array.isArray(value) && value.every((one) => item.check(one))),
  object: (fields: Record<string, Validator>) => make((value) => fits(fields, value)),
  optional: (validator: Validator): Validator => ({ check: validator.check, optional: true }),
};

/** A function's arguments checked against its validators: refused as Convex refuses them, before anything runs. */
export function checkArgs(fields: Record<string, Validator>, args: Record<string, unknown>): void {
  if (!fits(fields, args)) throw new ArgsError("Value does not match validator.");
}
