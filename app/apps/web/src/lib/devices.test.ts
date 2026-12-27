import { describe, expect, it } from "vitest";

import { clientTarget, deviceFor, machinePath, pageOn, selection, type Directory } from "./devices";

const MINI = "macmini-12345";

describe("a tab's computer", () => {
  it("scopes API, socket and media paths once and preserves encoded parameters", () => {
    for (const path of ["/api/ws?patches=1", "/api/chat-queue/idea/two%20words", "/api/projects/p/media/m/proxy?name=a%2Fb", "/fonts/title.ttf", "/v1/3dtiles/root.json"]) {
      const remote = machinePath(path, MINI);
      expect(remote).toBe("/api/devices/" + MINI + path);
      expect(machinePath(remote, MINI)).toBe(remote);
      expect(machinePath(path, null)).toBe(path);
    }
    for (const path of ["/icons/default.svg", "https://example.org/api/feed", "blob:clip"]) {
      expect(machinePath(path, MINI)).toBe(path);
    }
    expect(() => machinePath("/api/devices/another-123/api/jobs", MINI)).toThrow("different computer");
    expect(pageOn("/p/foo?frame=3#start", MINI)).toBe("/p/foo?frame=3&machine=macmini-12345#start");
    expect(pageOn("/p/foo", null)).toBe("/p/foo");
    expect(pageOn("/p/foo?machine=macmini-12345&frame=3#start", null)).toBe("/p/foo?frame=3#start");
  });

  it("never interprets a broken machine link as a local selection", () => {
    expect(selection("")).toBeNull();
    expect(selection("?machine=" + MINI)).toBe(MINI);
    for (const malformed of ["?machine=", "?machine=../etc", "?machine=mini-1234&machine=mini-1235", "?machine=https://other.example"]) {
      const selected = selection(malformed);
      expect(selected).toBe("");
      expect(() => machinePath("/api/projects", selected)).toThrow();
    }
  });

  it("can explicitly target the desktop from a tab on another machine", () => {
    const devices: Directory["devices"] = [MINI, "desktop-123"].map((machine) =>
      ({ name: machine, machine, kind: "desktop", model: null, build: null, persistent: true, online: true }));
    const desktop = { devices, local: "desktop-123" };
    expect(deviceFor(desktop, null)).toBe(devices[1]);
    expect(clientTarget(desktop, devices[1])).toBeNull();
    expect(clientTarget(desktop, devices[0])).toBe(MINI);
    expect(deviceFor({ devices, local: null }, null)).toBeUndefined();
  });
});
