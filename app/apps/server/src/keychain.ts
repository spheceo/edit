// Signed Mac builds keep each Edit home's rotating refresh token in a native
// Keychain item. Keychain operations never ask macOS to display a prompt.
// Unreadable older items can stay in place while Edit keeps a new sign-in
// under a different account within that same keychain. Unsigned/ad-hoc builds
// use a private sign-in.json, as on Linux. EDIT_KEYCHAIN_FILE puts it in a file of one's own (tests, a headless
// install); the home remembers that file (`<home>/sign-in.where`), so every later start of the same home, from any
// shell or launchd, comes up signed in without it (Dec 1: `edit whoami` started prod from a shell without it, signed out).

import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { dirname, join } from "node:path";

import { native } from "./native/index.ts";
import { EDIT_TEAM, teamOf } from "./update.ts";

const SERVICE = "Edit (accounts.spheceo.com)";
const ITEM_NOT_FOUND = -25300;
const SIGNED_OUT = "!";

function account(home: string): string {
  return `home-${createHash("sha256").update(home).digest("hex").slice(0, 16)}`;
}

let signed: boolean | undefined;

/** Where this home's sign-in file was put with EDIT_KEYCHAIN_FILE, kept beside it. */
const WHERE = "sign-in.where";

function file(home: string): string | null {
  const given = process.env.EDIT_KEYCHAIN_FILE;
  const where = join(home, WHERE);
  if (given !== undefined && given !== "") {
    try {
      if (!fs.existsSync(where) || fs.readFileSync(where, "utf8").trim() !== given) {
        fs.mkdirSync(home, { recursive: true });
        fs.writeFileSync(where, `${given}\n`, { mode: 0o600 });
      }
    } catch {
      // Only this run has it, as before.
    }
    return given;
  }
  try {
    const remembered = fs.readFileSync(where, "utf8").trim();
    if (remembered !== "" && fs.existsSync(remembered)) return remembered;
  } catch {
    // None remembered.
  }
  signed ??= process.platform === "darwin" && teamOf(process.execPath) === EDIT_TEAM;
  return signed ? null : join(home, "sign-in.json");
}

function readFileStore(path: string): Record<string, string> {
  try {
    return JSON.parse(fs.readFileSync(path, "utf8")) as Record<string, string>;
  } catch {
    return {};
  }
}

/** Written beside and renamed over: a token rotated and then half written would sign the person out. */
function writeFileStore(path: string, values: Record<string, string>): void {
  fs.mkdirSync(dirname(path), { recursive: true });
  const next = `${path}.${process.pid}.next`;
  fs.writeFileSync(next, JSON.stringify(values), { mode: 0o600 });
  fs.chmodSync(next, 0o600);
  fs.renameSync(next, path);
}

function checked(status: number, action: string): void {
  if (status !== 0) throw new Error(`the Keychain couldn't ${action} the sign-in (${status})`);
}

/** Keep readable items at their existing account. An update can succeed even when the item's ACL denies reads. */
function macItem(home: string): { id: string; value: string | null } {
  const original = account(home);
  const replacement = `native-${original}`;
  const keychain = native();
  const current = keychain.keychainGet(SERVICE, replacement);
  if (current.status !== ITEM_NOT_FOUND) {
    checked(current.status, "read");
    return { id: replacement, value: current.value === SIGNED_OUT ? null : current.value ?? null };
  }

  const old = keychain.keychainGet(SERVICE, original);
  // errSecInteractionNotAllowed or errSecAuthFailed. Let the user sign in again without touching that item.
  if (old.status === -25308 || old.status === -25293) return { id: replacement, value: null };
  if (old.status === ITEM_NOT_FOUND) return { id: original, value: null };
  checked(old.status, "read");
  return { id: original, value: old.value ?? null };
}

export const macKeychain = {
  get(home: string): string | null {
    return macItem(home).value;
  },
  set(home: string, value: string): void {
    checked(native().keychainSet(SERVICE, macItem(home).id, value), "save");
  },
  remove(home: string): void {
    const { id } = macItem(home);
    const original = account(home);
    const keychain = native();
    if (id !== original && keychain.keychainDelete(SERVICE, original) !== 0) {
      // Keep a sign-out marker so the old token stays ignored if its access changes later.
      checked(keychain.keychainSet(SERVICE, id, SIGNED_OUT), "clear");
      return;
    }
    checked(keychain.keychainDelete(SERVICE, id), "clear");
  },
};

/** This home's stored secret (its sign-in), or null. */
export async function get(home: string): Promise<string | null> {
  const store = file(home);
  return store === null ? macKeychain.get(home) : readFileStore(store)[account(home)] ?? null;
}

/** Keeps this home's secret (replacing what was there). */
export async function set(home: string, value: string): Promise<void> {
  if (!/^[A-Za-z0-9._~+/=-]{8,4096}$/u.test(value)) throw new Error("invalid refresh token");
  const store = file(home);
  if (store !== null) {
    writeFileStore(store, { ...readFileStore(store), [account(home)]: value });
    return;
  }
  macKeychain.set(home, value);
}

/** Forgets this home's secret. */
export async function remove(home: string): Promise<void> {
  const store = file(home);
  if (store !== null) {
    const values = readFileStore(store);
    delete values[account(home)];
    writeFileStore(store, values);
    return;
  }

  macKeychain.remove(home);
}
