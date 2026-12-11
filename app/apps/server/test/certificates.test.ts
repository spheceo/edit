// Every child process verifies HTTPS with the system's certificates (Nov 17, the M4: the watch tool's FFmpeg read R2
// without them and failed every window with "certificate verify failed").
import { expect, test } from "bun:test";
import * as fs from "node:fs";

import * as os from "node:os";
import { join } from "node:path";

import { shareCertificates, shareFontConfig, urlArgs } from "../src/tools.ts";

const system = ["/etc/ssl/cert.pem", "/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt"].find((file) => fs.existsSync(file));

test.skipIf(system === undefined)("the system's certificates are given to every child by OpenSSL's own variable, never over one already set", () => {
  const env: Record<string, string | undefined> = {};
  shareCertificates(env);
  expect(env.SSL_CERT_FILE).toBe(system);
  const set: Record<string, string | undefined> = { SSL_CERT_FILE: "/somewhere/own.pem" };
  shareCertificates(set);
  expect(set.SSL_CERT_FILE).toBe("/somewhere/own.pem");
  // This server's own children have it too.
  expect(process.env.SSL_CERT_FILE).toBeTruthy();
  // And an HTTPS input is given them by name as well.
  expect(urlArgs("https://r2.example/a.mp4").slice(0, 2)).toEqual(["-ca_file", system!]);
});

test("a computer with no fontconfig of its own gets a small one, so drawtext says no Fontconfig error (#178); one of its own or one set is kept", () => {
  const dir = fs.mkdtempSync(join(os.tmpdir(), "fonts-conf-"));
  try {
    const env: Record<string, string | undefined> = {};
    shareFontConfig(env, [join(dir, "none.conf")], dir);
    expect(env.FONTCONFIG_FILE).toBe(join(dir, "edit-fonts.conf"));
    const text = fs.readFileSync(env.FONTCONFIG_FILE!, "utf8");
    expect(text).toContain("<dir>/System/Library/Fonts</dir>");
    expect(text).toContain("<dir>/usr/share/fonts</dir>");
    const own = join(dir, "own.conf");
    fs.writeFileSync(own, "<fontconfig/>");
    const kept: Record<string, string | undefined> = {};
    shareFontConfig(kept, [own], dir);
    expect(kept.FONTCONFIG_FILE).toBeUndefined();
    const set: Record<string, string | undefined> = { FONTCONFIG_FILE: "/x/fonts.conf" };
    shareFontConfig(set, [join(dir, "none.conf")], dir);
    expect(set.FONTCONFIG_FILE).toBe("/x/fonts.conf");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
