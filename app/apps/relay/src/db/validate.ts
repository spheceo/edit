import { ArgsError } from "./port-kit";

/**
 * Convex's argument validators (`v` in convex/values) for the D1 ports, so a
 * port refuses exactly the arguments its Convex function refused, before
 * anything else runs (Convex checks them before the handler): a value of the
 * wrong type, a field missing, and a field the validator doesn't name, at any
 * depth (Convex's `v.object` is exact). The refusal is `ArgsError`, which the
 * relay answers as Convex's ArgumentValidationError (ports.ts `answerOf`).
 *
 * `token` is never a port's argument: on Convex it's the relay's service token,
 * which a port has no use for, so `parse` leaves it out before checking.
 */

export type Validator<T = unknown> = { check(value: unknown, path: string): asserts value is T; optional?: true };
export type Shape = Record<string, Validator>;
export type Decoded<V> = V extends Validator<infer T> ? T : never;
type OptionalKeys<S extends Shape> = { [K in keyof S]: S[K] extends { optional: true } ? K : never }[keyof S];
export type Parsed<S extends Shape> =
  { [K in Exclude<keyof S, OptionalKeys<S>>]: Decoded<S[K]> } &
  { [K in OptionalKeys<S>]?: Decoded<S[K]> };

const refuse = (path: string, wanted: string): never => {
  throw new ArgsError(`Value does not match validator. Path: ${path || "."} Validator: ${wanted}`);
};

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

export const v = {
  string: (): Validator<string> => ({ check: (value, path) => void (typeof value === "string" || refuse(path, "v.string()")) }),
  number: (): Validator<number> => ({ check: (value, path) => void (typeof value === "number" || refuse(path, "v.float64()")) }),
  boolean: (): Validator<boolean> => ({ check: (value, path) => void (typeof value === "boolean" || refuse(path, "v.boolean()")) }),
  null: (): Validator<null> => ({ check: (value, path) => void (value === null || refuse(path, "v.null()")) }),
  any: (): Validator => ({ check: (value, path) => void (value !== undefined || refuse(path, "v.any()")) }),
  /** One of these values (`v.literal(a)`, or `v.union(v.literal(a), v.literal(b)…)` as one). */
  literal: <T extends string | number | boolean>(...literals: T[]): Validator<T> => ({ check: (value, path) => void (literals.includes(value as T) || refuse(path, `v.literal(${literals.map((one) => JSON.stringify(one)).join(" | ")})`)) }),
  optional: <T>(inner: Validator<T>): Validator<T | undefined> & { optional: true } => ({ check: (value, path) => (value === undefined ? undefined : inner.check(value, path)), optional: true }),
  array: <T>(inner: Validator<T>): Validator<T[]> => ({
    check(value, path) {
      if (!Array.isArray(value)) refuse(path, "v.array()");
      (value as unknown[]).forEach((item, i) => inner.check(item, `${path}[${i}]`));
    },
  }),
  object: <S extends Shape>(shape: S): Validator<Parsed<S>> => ({ check: (value, path) => checkObject(shape, value, path) }),
  union: <V extends Validator[]>(...members: V): Validator<Decoded<V[number]>> => ({
    check(value, path) {
      for (const alternative of members) {
        const member: Validator = alternative;
        try {
          member.check(value, path);
          return;
        } catch (error) {
          if (!(error instanceof ArgsError)) throw error;
        }
      }
      refuse(path, "v.union()");
    },
  }),
};

function checkObject(shape: Record<string, Validator>, value: unknown, path: string): void {
  if (!isObject(value)) return refuse(path, "v.object()");
  for (const name of Object.keys(shape)) {
    const validator: Validator = shape[name];
    const field = value[name];
    if (field === undefined) {
      if (!validator.optional) refuse(`${path}.${name}`, "required");
      continue;
    }
    validator.check(field, `${path}.${name}`);
  }
  for (const [name, field] of Object.entries(value)) if (field !== undefined && !Object.hasOwn(shape, name)) refuse(`${path}.${name}`, "an extra field");
}

/** A port's arguments checked against its validators (Convex's `args`), the relay's `token` left out. */
export function parse<T = Record<string, unknown>>(shape: Record<string, Validator>, args: Record<string, unknown>): T {
  const { token: _token, ...rest } = args;
  checkObject(shape, rest, "");
  return rest as T;
}

/**
 * A function's arguments checked against its validator, as `parse`, but given back whole: a top-level `token` (the
 * relay's to Convex, which the relay checks itself and never passes on) is let through, not checked.
 */
export function validate<T = Record<string, unknown>>(args: Record<string, unknown>, shape: Record<string, Validator>): T {
  const { token: _token, ...rest } = args;
  checkObject(shape, rest, "");
  return args as T;
}

/** Who's asking (access.ts `callerArg`): optional. */
export const callerArg = v.optional(v.object({ sub: v.string(), admin: v.boolean(), perms: v.array(v.string()) }));
export type Caller = Decoded<typeof callerArg>;

/** Who did it, as kept on a row (creator.ts `creatorFields`). */
export const creatorFields = v.object({ sub: v.string(), name: v.string(), email: v.optional(v.string()), picture: v.optional(v.string()) });
export type Creator = Decoded<typeof creatorFields>;

/** creator.ts `keptCreator`: each part within reason, absent parts left out. */
export const keptCreator = (actor: Creator): Creator => ({
  sub: actor.sub.slice(0, 200),
  name: actor.name.slice(0, 200),
  ...(actor.email ? { email: actor.email.slice(0, 254) } : {}),
  ...(actor.picture ? { picture: actor.picture.slice(0, 2000) } : {}),
});

/** creator.ts `shownCreator`: no email. */
export const shownCreator = (creator: Creator | undefined) => (creator ? { sub: creator.sub, name: creator.name, picture: creator.picture ?? null } : null);
