// Every function of accounts' convex/accounts.ts, which the accounts Worker calls (its store): part of the backend
// gate (forwarded.ts). Written out rather than taken from the ports, so a port can't vouch for itself; checked against
// accounts.ts, the ports and the scenarios by scripts/d1/scenarios/accounts-functions.ts. Free of Worker imports, so
// the scripts can read it.

export const ACCOUNTS_FUNCTIONS = [
  "addPermission", "addPerson", "answerDevice", "apps", "auditLog", "botConnected", "bots", "channels", "checkDevice", "dismissRequest", "editDevices", "endBot", "endSession", "exchangeCode",
  "fixing", "issueCode", "manifestFailed", "me", "migrateToV2", "overview", "person", "pollDevice", "refresh", "removeMachine", "removePerson",
  "revoke", "saveManifest", "seed", "setAccess", "setAdmin", "setFixer", "setPermissions", "signIn", "signOutEverywhere", "startDevice",
].map((name) => `accounts:${name}`);
