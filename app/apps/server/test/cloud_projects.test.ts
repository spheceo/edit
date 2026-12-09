import { afterAll, beforeAll, expect, spyOn, test } from "bun:test";

import * as fs from "node:fs";
import * as path from "node:path";

import * as accounts from "../src/accounts.ts";
import * as cloud from "../src/cloud.ts";
import {
  BACKOFF_MAX,
  Cloud,
  Entry,
  liveHolder,
  open,
  readSettings,
  readState,
  remote,
  remove,
  routes,
  runStep,
  SETTINGS,
  STATE,
  STATE_DIR,
  summary,
  takeOver,
  writePrivate,
  list,
  creatorOf,
  cloudShape,
  hooks as cloudHooks,
  guardsTeamProjects,
  GUARDED,
  heldHere,
  now as clock,
  readOnly,
  releaseHere,
} from "../src/cloud_projects.ts";
import { DEFAULT_RELAY } from "../src/relay.ts";
import { baseRouter, respond } from "../src/http/server.ts";
import type { Project } from "../src/model.ts";
import { newProject } from "../src/project.ts";
import { NotHeldHere, nowMs, type Event } from "../src/store.ts";
import { fixtureHome, scratch } from "./helpers/home.ts";
import { MockServer } from "./mocks/server.ts";

const SETTINGS_1080 = { width: 1920, height: 1080, fps: 30 };

let mock: MockServer;
let restore: () => void;

beforeAll(() => {
  mock = MockServer.start();
  restore = mock.useEnv({ EDIT_RELAY_TOKEN: "cloud-token", EDIT_CLOUD_HOLDER: undefined });
  cloud.timing.sleep = async () => {};
});

afterAll(() => {
  restore();
  mock.stop();
});

const at = (start: number, seconds: number) => start + seconds * 1000;

test("a_new_project_takes_the_lock_then_pushes_after_a_pause", () => {
  const t0 = 1_000_000;
  const entry = Entry.fresh();
  expect(entry.lock).toEqual({ kind: "provisional" });
  // New: dirty from the start, so the lock is asked for straight away.
  expect(entry.step(t0)).toBe("Acquire");
  entry.acquired("token", t0);
  entry.wrote(t0);
  // Edits keep coming: the push waits for a pause.
  expect(entry.step(at(t0, 1))).toBeNull();
  entry.wrote(at(t0, 1));
  expect(entry.step(at(t0, 6))).toBeNull();
  expect(entry.step(at(t0, 7))).toBe("Push");
  // A change during the push keeps it dirty for another.
  const edits = entry.edits;
  entry.wrote(at(t0, 7));
  entry.pushed(1, edits);
  expect(entry.saved.dirty).toBe(true);
  expect(entry.saved.rev).toBe(1);
  expect(entry.step(at(t0, 14))).toBe("Push");
  entry.pushed(2, entry.edits);
  expect(entry.saved.dirty).toBe(false);
  expect(entry.status(true).sync).toBe("synced");
});

// Nov 8 audit (2b): the lock went after a minute without a write even with
// the editor open, so the next keystroke waited on the network to take it
// again (and could be refused). It follows presence now.
test("a_held_lock_follows_presence_open_with_no_writes_for_ten_minutes_then_gone_on_close_or_ttl", () => {
  const t0 = 1_000_000;
  const entry = new Entry({ rev: 0, dirty: false });
  // Opened here: taken.
  entry.viewers.set("ui", t0);
  expect(entry.step(t0)).toBe("Acquire");
  entry.acquired("token", t0);
  // Ten minutes open with no write, the heartbeat every 30 s: renewed, never let go.
  let renewals = 0;
  for (let second = 1; second <= 600; second++) {
    if (second % 30 === 0) entry.viewers.set("ui", at(t0, second));
    const step = entry.step(at(t0, second));
    expect(step === null || step === "Renew").toBe(true);
    if (step === "Renew") {
      renewals++;
      entry.renewedAt = at(t0, second);
    }
  }
  expect(renewals).toBe(20);
  expect(entry.lock).toEqual({ kind: "held" });
  // The heartbeat stops (the tab went): let go once the TTL has passed, not before.
  expect(entry.step(at(t0, 600 + 74))).toBe("Renew");
  entry.renewedAt = at(t0, 674);
  expect(entry.step(at(t0, 600 + 76))).toBe("Release");
  entry.released();
  // An agent turn here takes it with nobody looking, and keeps it while it runs.
  expect(entry.step(at(t0, 700), true)).toBe("Acquire");
  entry.acquired("token2", at(t0, 700));
  expect(entry.step(at(t0, 1300), true)).toBe("Renew");
  entry.renewedAt = at(t0, 1300);
  // A write with nobody here keeps it a little (LINGER), then it goes.
  entry.changedAt = at(t0, 1301);
  expect(entry.step(at(t0, 1310))).toBeNull();
  expect(entry.step(at(t0, 1317))).toBe("Release");
  entry.released();
  // Closed here: let go once pushed, even within the heartbeat.
  entry.viewers.set("ui", at(t0, 1400));
  expect(entry.step(at(t0, 1400))).toBe("Acquire");
  entry.acquired("token3", at(t0, 1400));
  entry.viewers.delete("ui");
  entry.closing = true;
  expect(entry.step(at(t0, 1401))).toBe("Release");
});

test("closing_pushes_at_once_then_releases", () => {
  const t0 = 1_000_000;
  const entry = new Entry({ rev: 3, dirty: false, token: "t" });
  entry.renewedAt = t0;
  entry.viewers.set("ui", t0);
  entry.wrote(t0);
  entry.viewers.clear();
  entry.closing = true;
  // No waiting for the pause.
  expect(entry.step(t0)).toBe("Push");
  entry.pushed(4, entry.edits);
  expect(entry.step(t0)).toBe("Release");
  // Let go, it stays let go (the recent change doesn't take it again).
  const released = new Entry(entry.saved);
  released.changedAt = entry.changedAt;
  released.released();
  expect(released.step(at(t0, 1))).toBeNull();
  // An agent still writing keeps it.
  entry.wrote(at(t0, 1));
  expect(entry.closing).toBe(false);
  expect(entry.step(at(t0, 1))).toBeNull();
});

test("offline_edits_are_allowed_and_retried_with_backoff", () => {
  const t0 = 1_000_000;
  const entry = new Entry({ rev: 2, dirty: false });
  entry.wrote(t0);
  expect(entry.step(t0)).toBe("Acquire");
  entry.unreachable(t0);
  // Unknown becomes provisional: edits go on, queued.
  expect(entry.lock).toEqual({ kind: "provisional" });
  expect(entry.status(true).sync).toBe("offline");
  expect(entry.step(at(t0, 4))).toBeNull();
  expect(entry.step(at(t0, 5))).toBe("Acquire");
  entry.unreachable(at(t0, 5));
  expect(entry.step(at(t0, 14))).toBeNull();
  expect(entry.step(at(t0, 15))).toBe("Acquire");
  for (let n = 0; n < 10; n++) entry.unreachable(at(t0, 15));
  expect(entry.retryAt).toBe(at(t0, 15) + BACKOFF_MAX);
  entry.acquired("t", at(t0, 100));
  expect(entry.offline).toBe(false);
  expect(entry.step(at(t0, 100))).toBe("Push");
});

test("work asked here takes a provisional lock again once the cloud answers, even with no edit open or dirty", () => {
  const t0 = 1_000_000;
  const entry = new Entry({ rev: 2, dirty: false });
  entry.unreachable(t0);
  expect(entry.lock).toEqual({ kind: "provisional" });
  entry.asking = true;
  expect(entry.step(at(t0, 4), false, false)).toBeNull();
  expect(entry.step(at(t0, 5), false, false)).toBe("Acquire");
});

test("someone_elses_lock_is_read_only_and_watched_while_open", () => {
  const t0 = 1_000_000;
  const entry = new Entry({ rev: 0, dirty: false });
  entry.elsewhere("kenobi", t0);
  const status = entry.status(true);
  expect(status.sync).toBe("readonly");
  expect(status.holder).toBe("kenobi");
  // Nobody here looking: left alone.
  expect(entry.step(at(t0, 30))).toBeNull();
  entry.viewers.set("ui", at(t0, 30));
  expect(entry.step(at(t0, 30))).toBe("Check");
  entry.checkedAt = at(t0, 30);
  expect(entry.step(at(t0, 55))).toBeNull();
  expect(entry.step(at(t0, 60))).toBe("Check");
  // A pull asked for goes first, whatever the lock.
  entry.wantPull = true;
  expect(entry.step(at(t0, 61))).toBe("Pull");
});

test("a_busy_entry_waits_and_cloud_off_says_so", () => {
  const t0 = 1_000_000;
  const entry = Entry.fresh();
  entry.busy = "Acquire";
  expect(entry.step(t0)).toBeNull();
  expect(entry.status(false).sync).toBe("off");
  entry.busy = "Push";
  expect(entry.status(true).sync).toBe("syncing");
  entry.busy = null;
  entry.note = { kind: "error", message: "refused" };
  expect(entry.status(true).sync).toBe("error");
  expect(entry.status(true).message).toBe("refused");
  entry.pushed(1, entry.edits);
  expect(entry.status(true).sync).toBe("synced");
});

// Dec 4, #96: two projects held, their exports uploading; `uploadUrl` and `renewLock` both timed out at 15 s, and the
// renewals waited out the pushes' backoff (up to a minute) while the two-minute lease ran down.
test("a_held_lock_is_renewed_on_its_own_short_retry_never_behind_a_failed_push_and_said_once_the_lease_is_at_risk", () => {
  const t0 = 1_000_000;
  const entry = new Entry({ rev: 3, dirty: true, token: "t" });
  entry.renewedAt = t0;
  // A push failed twice: the pushes back off.
  entry.unreachable(at(t0, 5));
  entry.unreachable(at(t0, 10));
  expect(entry.retryAt).toBe(at(t0, 20));
  expect(entry.step(at(t0, 15))).toBeNull();
  // The renewal is due at 30 s: it goes, the pushes' backoff or not.
  entry.retryAt = at(t0, 70);
  expect(entry.step(at(t0, 30))).toBe("Renew");
  // It fails (the relay didn't answer): tried again 5 s on, still not behind the pushes.
  expect(entry.renewFailed(at(t0, 55), "it didn't answer within 25 s")).toBeNull();
  expect(entry.step(at(t0, 57))).toBeNull();
  expect(entry.step(at(t0, 60))).toBe("Renew");
  // Failing again with the lease at risk: said, and `edit hold` says for how long.
  expect(entry.renewFailed(at(t0, 85), "it didn't answer within 25 s")).toBe("its lock hasn't been renewed for 85 s (it didn't answer within 25 s): its lease runs out in 35 s unless a renewal gets through, and then another computer could take it");
  expect(entry.unrenewedFor(at(t0, 85))).toBe(85_000);
  expect(entry.step(at(t0, 90))).toBe("Renew");
  // Said once, not at every failure after.
  expect(entry.renewFailed(at(t0, 92), "it didn't answer within 25 s")).toBeNull();
  // Renewed: all clear.
  entry.renewedAt = at(t0, 95);
  entry.succeeded();
  expect(entry.unrenewedFor(at(t0, 96))).toBeNull();
  expect(entry.step(at(t0, 100))).toBe("Push");
});

test("a_long_push_or_pull_keeps_the_lease_alive_beside_it", () => {
  const t0 = 1_000_000;
  const entry = new Entry({ rev: 3, dirty: true, token: "t" });
  entry.renewedAt = t0;
  entry.busy = "Push";
  // Nothing due yet, and the step itself can't renew while it runs.
  expect(entry.keepAliveDue(at(t0, 10))).toBe(false);
  expect(entry.step(at(t0, 50))).toBeNull();
  expect(entry.keepAliveDue(at(t0, 50))).toBe(true);
  entry.renewing = true;
  expect(entry.keepAliveDue(at(t0, 51))).toBe(false);
  entry.renewing = false;
  // Never beside a renewal or release of its own, nor for a lock not held.
  entry.busy = "Renew";
  expect(entry.keepAliveDue(at(t0, 50))).toBe(false);
  entry.busy = "Pull";
  entry.lock = { kind: "elsewhere", holder: "kenobi" };
  expect(entry.keepAliveDue(at(t0, 50))).toBe(false);
});

test("a_token_from_before_a_restart_is_renewed_first", () => {
  const entry = new Entry({ rev: 5, dirty: false, token: "old" });
  expect(entry.lock).toEqual({ kind: "held" });
  // A turn picked up again after the restart keeps it, as does an editor open on it; nobody here, it's let go.
  expect(entry.step(performance.now(), true)).toBe("Renew");
  entry.renewedAt = performance.now();
  entry.viewers.set("ui", performance.now());
  expect(entry.step(performance.now())).toBeNull();
  entry.viewers.clear();
  expect(entry.step(performance.now())).toBe("Release");
});

test("settings_are_private_and_writes_follow_the_lock", () => {
  const { dir: home, cleanup } = scratch("cloud-settings");
  try {
    // Written for this user only; a token saved there before sign-in is ignored.
    writePrivate(`${home}/${SETTINGS}`, JSON.stringify({ token: "secret-token", holder: "Sphe's Mac" }));
    expect(fs.statSync(`${home}/${SETTINGS}`).mode & 0o777).toBe(0o600);
    expect(readSettings(home)).toEqual({ holder: "Sphe's Mac" });

    // Writes follow the lock: someone else's is refused, saying who.
    const entry = new Entry({ rev: 0, dirty: false });
    const now = performance.now();
    expect(entry.permission(now)).toEqual({ kind: "ask" });
    entry.elsewhere("kenobi", now);
    const refused = entry.permission(now);
    expect(refused.kind === "refuse" && refused.why.startsWith("kenobi is editing")).toBe(true);
    // Old news is checked again: they may have let go.
    expect(entry.permission(at(now, 31))).toEqual({ kind: "ask" });
    entry.acquired("t", now);
    expect(entry.permission(now)).toEqual({ kind: "allow" });
    expect(Entry.fresh().permission(now)).toEqual({ kind: "allow" });

    // What's kept per project survives a restart (no global settings
    // touched: `Cloud.open` isn't used here).
    const kept = new Cloud(home, "kenobi", readSettings(home));
    kept.projects.set("p3-3", Entry.fresh());
    kept.wrote("p3-3");
    kept.projects.set("p4-4", new Entry({ rev: 9, dirty: false, token: "lock" }));
    kept.persist();
    expect(fs.statSync(`${home}/${STATE_DIR}/${STATE}`).mode & 0o777).toBe(0o600);
    const state = readState(home);
    expect(state.get("p3-3")!.dirty).toBe(true);
    expect(state.get("p4-4")!.rev).toBe(9);
    expect(new Entry(state.get("p4-4")!).lock).toEqual({ kind: "held" });
    // serde's shape: the token left out when there's none; made here, it's worked on here from the start.
    expect(JSON.parse(fs.readFileSync(`${home}/${STATE_DIR}/${STATE}`, "utf8"))).toEqual({
      "p3-3": { rev: 0, dirty: true, worked: true },
      "p4-4": { rev: 9, dirty: false, token: "lock", worked: false },
    });
    if (process.env.EDIT_CLOUD_HOLDER === undefined) expect(kept.holder()).toMatch(/^Sphe's Mac #[a-z0-9]{12}$/);
    // A lock kept by a build from before #43 says nothing of who worked on it: read as worked on, so what a turn left
    // under way (its renders) goes on after the update; one this build kept says so either way (the #43 review).
    fs.writeFileSync(`${home}/${STATE_DIR}/${STATE}`, JSON.stringify({ "p5-5": { rev: 4, dirty: false, token: "older" }, "p6-6": { rev: 4, dirty: false } }));
    const upgraded = readState(home);
    expect(new Entry(upgraded.get("p5-5")!).worked).toBe(true);
    expect(upgraded.get("p6-6")!.worked).toBeUndefined();
    const looked = new Entry({ rev: 4, dirty: false });
    looked.acquired("mine", now);
    const again = new Cloud(home, "kenobi");
    again.projects.set("p7-7", looked);
    again.persist();
    expect(JSON.parse(fs.readFileSync(`${home}/${STATE_DIR}/${STATE}`, "utf8"))["p7-7"]).toEqual({ rev: 4, dirty: false, token: "mine", worked: false });
    expect(new Entry(readState(home).get("p7-7")!).worked).toBe(false);
  } finally {
    cleanup();
  }
});

test("summaries_and_copies_read_well", () => {
  const project = newProject("p1-1", "Case", SETTINGS_1080);
  const said = summary(project);
  expect(said.clips).toBe(0);
  expect(said.fps).toBe(project.settings.fps);
  expect(JSON.stringify(said).length < 64 * 1024).toBe(true);
  expect(liveHolder({ holder: "kenobi", until: nowMs() + 60_000 })).toBe("kenobi");
  expect(liveHolder({ holder: "kenobi", until: 1 })).toBeNull();
  expect(liveHolder(null)).toBeNull();
});

// ---------------------------------------------------------------------------
// Against the mock relay's Convex: whole flows, as the loop runs them.

function setup(name: string) {
  const fixture = fixtureHome(name, { machine: "this-mac" });
  const projects = new Cloud(fixture.home, "this-mac");
  projects.attach(fixture.store);
  const events: Event[] = [];
  fixture.store.subscribe((event) => events.push(event));
  return { ...fixture, projects, events };
}

test("a new project takes the lock on its first push, which lands as rev 1 with its summary", async () => {
  const { app, store, projects, cleanup } = setup("cloud-push");
  try {
    const id = store.create("Case", SETTINGS_1080).project.id;
    expect(projects.isCloud(id)).toBe(true);
    await runStep(app, projects, id, "Acquire");
    expect(projects.status(id).lock).toBe("held");
    await store.update(id, "test", (project) => {
      project.name = "Case 2";
    });
    await runStep(app, projects, id, "Push");
    expect(projects.status(id)).toMatchObject({ sync: "synced", rev: 1, dirty: false });
    const row = mock.cloud.convex.projects.get(id)!;
    expect(row.rev).toBe(1);
    expect(row.updatedBy).toMatch(/^this-mac #[a-z0-9]{12}$/);
    expect(row.summary).toMatchObject({ clips: 0, media: 0, width: 1920, subtitles: false });
    expect(mock.cloud.convex.body(id)!.name).toBe("Case 2");
    // Let go: anyone may take it now.
    await runStep(app, projects, id, "Release");
    expect(mock.cloud.convex.locks.has(id)).toBe(false);
    expect(projects.status(id).lock).toBe("unknown");
  } finally {
    cleanup();
  }
});

test("what's pushed is the project as the cloud is sent it (`hooks.outgoing`), and that push is known as this machine's own", async () => {
  const { app, store, projects, cleanup } = setup("cloud-outgoing");
  const before = cloudHooks.outgoing;
  try {
    const id = store.create("Case", SETTINGS_1080).project.id;
    // A clear still here, its render in the cloud (effects.ts `forCloud`).
    cloudHooks.outgoing = (_app, _id, project) => ({ ...project, name: `${project.name} (as sent)` });
    await runStep(app, projects, id, "Acquire");
    await runStep(app, projects, id, "Push");
    expect(mock.cloud.convex.body(id)!.name).toBe("Case (as sent)");
    expect(store.get(id)!.project.name).toBe("Case");
    expect(projects.status(id)).toMatchObject({ sync: "synced", rev: 1, dirty: false });
    await runStep(app, projects, id, "Release");
  } finally {
    cloudHooks.outgoing = before;
    cleanup();
  }
});

test("a test Edit talking to the team's relay keeps off the team's projects unless told to (Nov 17: kenobi's test server pushed 16 revisions of Cops Found 3 Bodies)", () => {
  const home = `${process.env.HOME}/.edit`;
  // The team's installs: a release in ~/.edit.
  expect(guardsTeamProjects({}, true)).toBe(false);
  expect(guardsTeamProjects({ EDIT_HOME: home }, true)).toBe(false);
  // A build from the checkout, or a release in a test home, against the team's relay.
  expect(guardsTeamProjects({}, false)).toBe(true);
  expect(guardsTeamProjects({ EDIT_RELAY_URL: DEFAULT_RELAY }, false)).toBe(true);
  expect(guardsTeamProjects({ EDIT_HOME: "/Users/someone/.cache/edit-fr/home" }, true)).toBe(true);
  // Dev's relay, a local one or the tests': its own cloud, nothing of the team's.
  expect(guardsTeamProjects({ EDIT_RELAY_URL: "https://edit-relay-dev.sphe-g-personal.workers.dev" }, false)).toBe(false);
  // On purpose.
  expect(guardsTeamProjects({ EDIT_PROD_LOCKS: "1" }, false)).toBe(false);
  expect(readOnly(GUARDED)).toBe("This Edit is a test build talking to the team's cloud, so the team's projects are read-only here.");
});

test("a write to a project someone else holds is refused, saying who; one nobody holds takes the lock first", async () => {
  const { store, projects, cleanup } = setup("cloud-refuse");
  try {
    const theirs = store.create("Theirs", SETTINGS_1080).project.id;
    const mine = store.create("Mine", SETTINGS_1080).project.id;
    for (const id of [theirs, mine]) projects.projects.set(id, new Entry({ rev: 0, dirty: false }));
    mock.cloud.convex.lockFor(theirs, "kenobi");
    await expect(store.update(theirs, "agent", (project) => void (project.name = "x"))).rejects.toThrow(
      "kenobi is editing this project, so it's read-only here until they close it (or you take over in the editor).",
    );
    expect(projects.status(theirs)).toMatchObject({ lock: "elsewhere", holder: "kenobi", sync: "readonly" });
    // Asked again only once it's old news.
    const asked = mock.calls("/v1/cloud/convex").length;
    await expect(store.update(theirs, "agent", () => {})).rejects.toThrow("kenobi is editing");
    expect(mock.calls("/v1/cloud/convex").length).toBe(asked);
    await store.update(mine, "agent", (project) => void (project.name = "Mine 2"));
    expect(projects.status(mine)).toMatchObject({ lock: "held", dirty: true, sync: "pending" });
    expect(mock.cloud.convex.locks.get(mine)!.holder).toBe(projects.holder());
  } finally {
    cleanup();
  }
});

test("Edit's own work never takes a cloud project's lock: written only while this machine holds it, confirmed since it started (Dec 1, #35)", async () => {
  const { app, store, projects, cleanup } = setup("cloud-background");
  try {
    const nobodys = store.create("Nobody's", SETTINGS_1080).project.id;
    const theirs = store.create("Theirs", SETTINGS_1080).project.id;
    const kept = store.create("Kept from before a restart", SETTINGS_1080).project.id;
    const mine = store.create("Mine", SETTINGS_1080).project.id;
    const fresh = store.create("Made here", SETTINGS_1080).project.id;
    for (const id of [nobodys, theirs]) projects.projects.set(id, new Entry({ rev: 3, dirty: false }));
    projects.projects.set(mine, new Entry({ rev: 0, dirty: false }));
    // A token kept from before a restart: it may be another computer's lock by now.
    projects.projects.set(kept, new Entry({ rev: 3, dirty: false, token: "old" }));
    mock.cloud.convex.lockFor(theirs, "mandalorian");
    const background = (id: string) => store.update(id, "effects", (project) => void (project.name = `${project.name} +`), undefined, { background: true });
    const asked = mock.calls("/v1/cloud/convex").length;
    // Nobody here has it, another computer does, or the lock isn't confirmed this run: refused, and the cloud isn't even asked.
    for (const id of [nobodys, theirs, kept]) await expect(background(id)).rejects.toBeInstanceOf(NotHeldHere);
    expect(mock.calls("/v1/cloud/convex").length).toBe(asked);
    expect(mock.cloud.convex.locks.get(nobodys)).toBeUndefined();
    expect(mock.cloud.convex.locks.get(theirs)!.holder).toBe("mandalorian");
    for (const id of [nobodys, theirs, kept]) expect(projects.status(id).dirty).toBe(false);
    // Nor does its work running here take one: only a lock held here is kept while it lands.
    expect(projects.projects.get(nobodys)!.step(nowMs(), false, true)).toBeNull();
    // Held here and worked on here (a person or the agent changed it): written.
    await runStep(app, projects, mine, "Acquire");
    await store.update(mine, "agent", (project) => void (project.name = "Mine"));
    await background(mine);
    expect(store.get(mine)!.project.name).toBe("Mine +");
    expect(projects.holdsHere(mine)).toBe(true);
    // A project made here, not up yet: its own.
    await background(fresh);
    // Signed out: no cloud project is this machine's to change by itself, whatever it held.
    const out = mock.useEnv({ EDIT_RELAY_TOKEN: undefined });
    try {
      expect(projects.holdsHere(mine)).toBe(false);
      await expect(background(mine)).rejects.toThrow("signed out");
      expect(projects.holdsHere(fresh)).toBe(true);
    } finally {
      out();
    }
    // A local project (not the cloud's) is always this machine's.
    projects.forget(nobodys);
    await background(nobodys);
  } finally {
    cleanup();
  }
});

test("edit hold lists what this machine holds and why; edit release pushes its changes then lets go, and Edit's own work doesn't take it back (Dec 1, #35)", async () => {
  const { app, store, projects, cleanup } = setup("cloud-hold-release");
  try {
    const id = store.create("SMART Cops", SETTINGS_1080).project.id;
    const other = store.create("Not held", SETTINGS_1080).project.id;
    projects.projects.set(other, new Entry({ rev: 3, dirty: false }));
    await runStep(app, projects, id, "Acquire");
    await store.update(id, "agent", (project) => void (project.name = "SMART Cops 2"));
    projects.viewing(id, "page");
    expect(heldHere(app)).toEqual([{ id, name: "SMART Cops 2", rev: 0, confirmed: true, keeping: ["open in the editor here", "changes not pushed yet"] }]);
    expect(await releaseHere(app, other)).toMatchObject({ released: false });
    const done = await releaseHere(app, id);
    expect(done).toMatchObject({ released: true, note: expect.stringContaining("open in the editor") });
    expect(mock.cloud.convex.body(id)!.name).toBe("SMART Cops 2");
    expect(mock.cloud.convex.locks.has(id)).toBe(false);
    expect(projects.status(id)).toMatchObject({ lock: "unknown", dirty: false });
    expect(heldHere(app)).toEqual([]);
    // Edit's own work on it running here keeps nothing it doesn't hold.
    expect(projects.projects.get(id)!.step(nowMs(), false, true)).toBeNull();
  } finally {
    cleanup();
  }
});

test("edit release whose push fails keeps the project here as it was: open in the editor, it's never let go by the push that goes up later (the Dec 1 review of #35)", async () => {
  const { app, store, projects, cleanup } = setup("cloud-release-kept");
  try {
    const id = store.create("SMART Cops", SETTINGS_1080).project.id;
    await runStep(app, projects, id, "Acquire");
    await runStep(app, projects, id, "Push");
    await store.update(id, "agent", (project) => void (project.name = "SMART Cops 2"));
    projects.viewing(id, "page");
    const back = mock.useEnv({ EDIT_RELAY_URL: "http://127.0.0.1:9" });
    try {
      await expect(releaseHere(app, id)).rejects.toThrow("kept here");
    } finally {
      back();
    }
    const entry = projects.projects.get(id)!;
    expect(entry.watched(clock())).toBe(true);
    expect(entry.closing).toBe(false);
    // Back on line, its changes go up by themselves and the lock stays: the editor here still has it open.
    entry.retryAt = null;
    await runStep(app, projects, id, "Push");
    expect(projects.status(id)).toMatchObject({ lock: "held", dirty: false });
    expect(entry.step(clock())).not.toBe("Release");
    expect(mock.cloud.convex.locks.has(id)).toBe(true);
    expect(heldHere(app)[0]?.keeping).toContain("open in the editor here");
  } finally {
    cleanup();
  }
});


test("an agent write pauses while a held lock's lease may have lapsed and resumes when renewal succeeds", async () => {
  const { app, store, projects, cleanup } = setup("cloud-lock-lapse");
  try {
    const id = store.create("Case", SETTINGS_1080).project.id;
    await runStep(app, projects, id, "Acquire");
    const entry = projects.projects.get(id)!;
    entry.renewedAt = clock() - 110_000;
    entry.renewFailures = 2;
    await expect(store.update(id, "agent", (project) => void (project.name = "unsafe"))).rejects.toThrow(/lease may have lapsed|hasn't been renewed/);
    expect(projects.status(id)).toMatchObject({ writable: false, unrenewed_s: 110 });
    expect(store.get(id)!.project.name).toBe("Case");
    entry.renewedAt = clock();
    entry.succeeded();
    await store.update(id, "agent", (project) => void (project.name = "safe again"));
    expect(store.get(id)!.project.name).toBe("safe again");
    expect(projects.status(id).writable).toBe(true);
  } finally {
    cleanup();
  }
});

test("offline, writes go ahead and are queued", async () => {
  const { store, projects, cleanup } = setup("cloud-offline");
  try {
    const id = store.create("Case", SETTINGS_1080).project.id;
    projects.projects.set(id, new Entry({ rev: 2, dirty: false }));
    const back = mock.useEnv({ EDIT_RELAY_URL: "http://127.0.0.1:9" });
    try {
      await store.update(id, "agent", (project) => void (project.name = "offline edit"));
    } finally {
      back();
    }
    expect(projects.status(id)).toMatchObject({ lock: "provisional", sync: "offline", dirty: true });
  } finally {
    cleanup();
  }
});

test("its own save that landed while its answer was lost is no conflict: no copy, the rev taken (card 2, Oct 28)", async () => {
  const { app, store, projects, cleanup } = setup("cloud-own-save");
  try {
    const id = store.create("Case", SETTINGS_1080).project.id;
    await runStep(app, projects, id, "Acquire");
    await runStep(app, projects, id, "Push");
    await store.update(id, "test", (project) => void (project.name = "Case (my edit)"));
    // This very edit reached the cloud as rev 2, but the answer never came back (a timeout under load).
    mock.cloud.convex.saveElsewhere(structuredClone(store.get(id)!.project) as unknown as Record<string, unknown>, "kenobi");
    await runStep(app, projects, id, "Push");
    expect(store.list().some((summary) => summary.name.endsWith("(conflicted copy)"))).toBe(false);
    expect(store.get(id)!.project.name).toBe("Case (my edit)");
    expect(projects.status(id)).toMatchObject({ rev: 2, dirty: false });
  } finally {
    cleanup();
  }
});

test("a conflict keeps this machine's changes aside for good and takes the cloud's version: no copy", async () => {
  const { app, store, projects, events, cleanup } = setup("cloud-conflict");
  try {
    const id = store.create("Case", SETTINGS_1080).project.id;
    await runStep(app, projects, id, "Acquire");
    await runStep(app, projects, id, "Push");
    // Another machine saves rev 2 meanwhile (its lock came and went).
    const theirs: Project = { ...structuredClone(store.get(id)!.project), name: "Case (their edit)" };
    mock.cloud.convex.saveElsewhere(theirs as unknown as Record<string, unknown>, "kenobi");
    await store.update(id, "test", (project) => void (project.name = "Case (my edit)"));
    await runStep(app, projects, id, "Push");
    expect(store.get(id)!.project.name).toBe("Case (their edit)");
    // No "(conflicted copy)" anywhere: one project, here and in the cloud.
    expect(store.list().map((summary) => summary.id)).toEqual([id]);
    expect(mock.cloud.convex.body(id)!.name).toBe("Case (their edit)");
    // This machine's version is kept aside (out of the history's rotation and the cache cleaner's reach), listed for the agent.
    const kept = store.kept(id);
    expect(kept).toHaveLength(1);
    expect(kept[0]!.why).toBe("overtaken");
    expect(store.keptVersion(id, kept[0]!.name).name).toBe("Case (my edit)");
    expect(fs.existsSync(path.join(store.home, "projects", "kept", id, `${kept[0]!.name}.json`))).toBe(true);
    // Settled: nothing left saying "conflict"; told once, in a line.
    expect(projects.status(id)).toMatchObject({ sync: "synced", rev: 2, dirty: false });
    const said = events.find((event) => event.type === "cloud-conflict");
    expect(said).toEqual({
      type: "cloud-conflict",
      id,
      message: "“Case (my edit)” was changed on another computer meanwhile, so that version is open. Your last changes are kept on this computer: ask the agent to bring them back.",
    });
  } finally {
    cleanup();
  }
});

test("a project from the cloud says who started it: its own record, else Convex's (from before Edit kept one)", async () => {
  const { store, projects, cleanup } = setup("cloud-creator");
  try {
    expect(creatorOf({ sub: "s1", name: "Kenobi", picture: "https://lh3.googleusercontent.com/a/k=s96-c" })).toEqual({ sub: "s1", name: "Kenobi", picture: "https://lh3.googleusercontent.com/a/k=s96-c" });
    expect(creatorOf({ sub: "s1", name: "Kenobi" })).toEqual({ sub: "s1", name: "Kenobi" });
    for (const nobody of [null, {}, { sub: "", name: "x" }, { sub: "s1" }, "s1"]) expect(creatorOf(nobody)).toBeNull();
    const id = store.create("Case", SETTINGS_1080).project.id;
    const body = structuredClone(store.get(id)!.project) as unknown as Record<string, unknown>;
    delete body.created_by;
    mock.cloud.convex.saveElsewhere({ ...body, name: "kenobi's" }, "kenobi", { sub: "s1", name: "Kenobi", email: "kenobi@example.com" });
    projects.projects.set(id, new Entry({ rev: 0, dirty: false }));
    await store.update(id, "agent", (project) => void (project.name += " + agent"));
    expect(store.get(id)!.project).toMatchObject({ name: "kenobi's + agent", created_by: { sub: "s1", name: "Kenobi" } });
    // Never the email.
    expect(JSON.stringify(store.get(id)!.project)).not.toContain("kenobi@");
  } finally {
    cleanup();
  }
});

test("someone who can't work on a cloud project's kind of video isn't shown it, and it isn't brought here", async () => {
  const { app, store, projects, cleanup } = setup("cloud-kinds");
  try {
    expect(cloudShape({ style: "courtroom", subtitles: false, footageOnly: false })).toEqual({ style: "courtroom", subtitles: false, footageOnly: false, channel: null });
    expect(cloudShape(null)).toEqual({ style: "bodycam", subtitles: false, footageOnly: false, channel: null });
    const theirs = { ...newProject("p1-77", "Courtroom edit", SETTINGS_1080, "courtroom") } as unknown as Record<string, unknown>;
    mock.cloud.convex.saveElsewhere(theirs, "kenobi");
    mock.cloud.convex.projects.get("p1-77")!.summary = { style: "courtroom", subtitles: false, footageOnly: false };
    accounts.signedInForTests(["use", "video.subtitles"]);
    expect(((await list(app)).projects as { id: string }[]).map((one) => one.id)).not.toContain("p1-77");
    await expect(open(app, "p1-77", "ui-1")).rejects.toThrow("isn't available to your account");
    expect(store.get("p1-77")).toBeNull();
    expect(projects.projects.has("p1-77")).toBe(false);
    accounts.signedInForTests(["use", "edit.courtroom"]);
    expect(((await list(app)).projects as { id: string }[]).map((one) => one.id)).toContain("p1-77");
  } finally {
    accounts.resetForTests();
    cleanup();
  }
});

test("a save landing while the lock's first download runs is never written over", async () => {
  const { store, projects, cleanup } = setup("cloud-claim-race");
  const download = remote.download;
  try {
    const id = store.create("Case", SETTINGS_1080).project.id;
    // Kenobi saved a newer version; this machine hasn't asked about the lock yet.
    mock.cloud.convex.saveElsewhere({ ...structuredClone(store.get(id)!.project), name: "kenobi's" } as unknown as Record<string, unknown>, "kenobi");
    projects.projects.set(id, new Entry({ rev: 0, dirty: false }));
    let release = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let started = () => {};
    const downloading = new Promise<void>((resolve) => {
      started = resolve;
    });
    remote.download = async (url) => {
      started();
      await held;
      return download(url);
    };
    const first = store.update(id, "agent", (project) => void (project.name += " + agent"));
    await downloading;
    // The lock is ours now: the editor's save goes ahead meanwhile.
    await store.update(id, "ui", (project) => void (project.name = "my save"));
    release();
    await first;
    expect(store.get(id)!.project.name).toBe("my save + agent");
    expect(projects.dirty(id)).toBe(true);
  } finally {
    remote.download = download;
    cleanup();
  }
});

test("losing the lock with changes not pushed keeps them aside and goes read-only on the new holder's version", async () => {
  const { app, store, projects, events, cleanup } = setup("cloud-lost");
  try {
    const id = store.create("Case", SETTINGS_1080).project.id;
    await runStep(app, projects, id, "Acquire");
    await runStep(app, projects, id, "Push");
    await store.update(id, "test", (project) => void (project.name = "unpushed"));
    const stopped: string[] = [];
    const saved = cloudHooks.tookOver;
    cloudHooks.tookOver = (_app, project) => void stopped.push(project);
    // Kenobi takes over (force) and saves.
    const token = mock.cloud.convex.lockFor(id, "kenobi");
    expect(token).toContain("their-token");
    mock.cloud.convex.saveElsewhere({ ...structuredClone(store.get(id)!.project), name: "kenobi's" } as unknown as Record<string, unknown>, "kenobi");
    await runStep(app, projects, id, "Renew");
    expect(projects.status(id)).toMatchObject({ lock: "elsewhere", holder: "kenobi", sync: "readonly" });
    expect(store.get(id)!.project.name).toBe("kenobi's");
    expect(store.list().map((summary) => summary.id)).toEqual([id]);
    expect(store.kept(id).map((one) => store.keptVersion(id, one.name).name)).toEqual(["unpushed"]);
    expect(events.find((event) => event.type === "cloud-conflict")).toMatchObject({
      id,
      message: "kenobi took over “unpushed” before your last changes reached the cloud. They're kept on this computer: ask the agent to bring them back.",
    });
    // Heard at that renewal: the editor and the agent panel are told, and a turn running on it is stopped (agent.ts).
    expect(events.find((event) => event.type === "cloud-lost")).toMatchObject({ id, holder: "kenobi" });
    expect(stopped).toEqual([id]);
    cloudHooks.tookOver = saved;
    // Taking it back (force) shows their latest version, and it's ours again.
    await takeOver(app, id);
    expect(projects.status(id)).toMatchObject({ lock: "held", holder: null });
    expect(mock.cloud.convex.locks.get(id)!.holder).toBe(projects.holder());
  } finally {
    cleanup();
  }
});

test("opening a project only in the cloud downloads it, and an unknown one is no such project", async () => {
  const { app, store, projects, cleanup } = setup("cloud-open");
  try {
    const project = newProject("p42-1", "From kenobi", SETTINGS_1080);
    mock.cloud.convex.saveElsewhere(project as unknown as Record<string, unknown>, "kenobi");
    const status = await open(app, "p42-1", "ui-1");
    expect(store.get("p42-1")!.project.name).toBe("From kenobi");
    expect(status).toMatchObject({ cloud: true, lock: "held", rev: 1, sync: "synced" });
    await expect(open(app, "p404-1", "ui-1")).rejects.toThrow("no such project");
    expect(projects.isCloud("p404-1")).toBe(false);
    // The cloud's list says where each is.
    const listed = (await list(app)) as { projects: Record<string, unknown>[]; holder: string };
    expect(listed.holder).toBe(projects.holder());
    expect(listed.projects.find((item) => item.id === "p42-1")).toMatchObject({ name: "From kenobi", local: true, here: true, rev: 1 });
  } finally {
    cleanup();
  }
});

test("a finished project opened here only to look is never changed by Edit's own work, and closing it lets the lock go at once; a change made here, or an export asked here, lets that work go (Dec 2, #43)", async () => {
  const { app, store, projects, events, cleanup } = setup("cloud-open-to-look");
  const held = spyOn(cloudHooks, "held");
  try {
    const finished = newProject("p43-1", "1986 Female Felons", SETTINGS_1080);
    mock.cloud.convex.saveElsewhere(finished as unknown as Record<string, unknown>, "mandalorian #abcdefabcdef");
    // Clicked in the app (or `POST …/cloud/open` from the command): downloaded, its lock taken for the editor.
    const status = await open(app, "p43-1", "cli");
    expect(status).toMatchObject({ lock: "held", rev: 1, dirty: false });
    const rev = store.get("p43-1")!.rev;
    const saves = events.filter((event) => event.type === "project" && event.id === "p43-1").length;
    // Nobody has changed it here: nothing of Edit's own writes it (a render placed, a stand-in, a key, a backfill's cloud
    // key), nor takes the cloud's lock for it, and nothing waits on it to keep the lock.
    expect(projects.holdsHere("p43-1")).toBe(false);
    await expect(store.update("p43-1", "effects", (project) => void (project.name = "drawn over"), undefined, { background: true })).rejects.toBeInstanceOf(NotHeldHere);
    expect(store.get("p43-1")!.rev).toBe(rev);
    expect(events.filter((event) => event.type === "project" && event.id === "p43-1").length).toBe(saves);
    expect(projects.status("p43-1")).toMatchObject({ dirty: false, rev: 1 });
    expect(mock.cloud.convex.projects.get("p43-1")!.rev).toBe(1);
    expect(heldHere(app)[0]).toMatchObject({ id: "p43-1", keeping: ["open in the editor here"] });
    // Which computer edited it last, for `edit project`.
    const host = await import("../src/host.ts");
    expect((await host.projects(app, false)).find((row) => row.id === "p43-1")).toMatchObject({ edited_on: "mandalorian", cloud: true });
    // Closed: let go at once, nothing of Edit's own holding it.
    projects.closed("p43-1", "cli");
    const entry = projects.projects.get("p43-1")!;
    expect(entry.step(clock(), false, false)).toBe("Release");
    await runStep(app, projects, "p43-1", "Release");
    expect(mock.cloud.convex.locks.has("p43-1")).toBe(false);
    expect(heldHere(app)).toEqual([]);
    // Only for taking the lock (what waits on that is Edit's own work, which waits for this too): never as worked on here.
    expect(held.mock.calls).toEqual([["p43-1", false]]);

    // Opened again and changed here by a person (the page) or an agent: worked on here, so what waited may go now.
    await open(app, "p43-1", "page");
    // Edit's own tidying (an old copy renamed) is nobody's work, whoever saves it; a person's is, saved under the
    // cloud's name too (footage given again, the first import's choice of where footage lives).
    await store.update("p43-1", "cloud", (project) => void (project.name = "1986 Female Felons"), undefined, { upkeep: true });
    expect(projects.holdsHere("p43-1")).toBe(false);
    await store.update("p43-1", "cloud", (project) => void (project.name = "1986 Female Felons (cut 2)"));
    expect(projects.holdsHere("p43-1")).toBe(true);
    expect(held).toHaveBeenCalledWith("p43-1", true);
    await store.update("p43-1", "effects", (project) => void (project.name = "1986 Female Felons (cut 3)"), undefined, { background: true });
    // Kept across a restart while the lock is; gone with the lock.
    projects.persist();
    expect(readState(app.store.home).get("p43-1")!.worked).toBe(true);
    projects.closed("p43-1", "page");
    await runStep(app, projects, "p43-1", "Push");
    await runStep(app, projects, "p43-1", "Release");
    expect(projects.projects.get("p43-1")!.worked).toBe(false);
    projects.persist();
    expect(readState(app.store.home).get("p43-1")!.worked).toBeUndefined();

    // An export (or a look) asked here waits on Edit's own work: worked on here too. Asked before the lock is taken (an
    // export right as the project opens), it's kept for when it is; Edit's own work still waits for the lock.
    await open(app, "p43-1", "page");
    expect(projects.holdsHere("p43-1")).toBe(false);
    projects.asked("p43-1");
    expect(projects.holdsHere("p43-1")).toBe(true);
    projects.closed("p43-1", "page");
    await runStep(app, projects, "p43-1", "Release");
    projects.asked("p43-1");
    expect(projects.projects.get("p43-1")!.lock.kind).toBe("unknown");
    expect(projects.holdsHere("p43-1")).toBe(false);
    // Kept in memory only (the Dec 2 review): an export of a project nobody here holds never leaves it worked on for a
    // later look to find, after a restart or a release.
    projects.persist();
    expect(readState(app.store.home).get("p43-1")?.worked).toBeUndefined();
    expect(projects.projects.get("p43-1")!.asking).toBe(true);
    await open(app, "p43-1", "page");
    expect(projects.holdsHere("p43-1")).toBe(true);
    // Not while another computer edits it.
    projects.projects.get("p43-1")!.elsewhere("kenobi", clock());
    projects.asked("p43-1");
    expect(projects.projects.get("p43-1")!.worked).toBe(false);
    projects.projects.get("p43-1")!.released();
    // An agent turn running on it here is work on it too, before it has changed anything.
    mock.cloud.convex.locks.delete("p43-1");
    await open(app, "p43-1", "page");
    let turn = false;
    projects.working = (id) => turn && id === "p43-1";
    expect(projects.holdsHere("p43-1")).toBe(false);
    turn = true;
    expect(projects.holdsHere("p43-1")).toBe(true);
  } finally {
    held.mockRestore();
    cleanup();
  }
});

test("a file only this machine has goes up into a project held here only to look, without counting as work on it; never one it doesn't hold (Dec 9, a smoothed shot on JJ's Mac)", async () => {
  const { app, store, projects, cleanup } = setup("cloud-rescue");
  try {
    const finished = newProject("p45-1", "Officers Surprise Rookie Cop", SETTINGS_1080);
    mock.cloud.convex.saveElsewhere(finished as unknown as Record<string, unknown>, "mandalorian #abcdefabcdef");
    await open(app, "p45-1", "cli");
    expect(projects.holdsHere("p45-1")).toBe(false);
    await expect(store.update("p45-1", "cloud", (project) => void (project.name = "x"), undefined, { background: true })).rejects.toBeInstanceOf(NotHeldHere);
    // The backfill's cloud key: let through, and it goes up, but nobody has worked on it here, so closing lets the lock go.
    await store.update("p45-1", "cloud", (project) => void (project.name = "Officers Surprise Rookie Cop (key)"), undefined, { background: "rescue" });
    expect(projects.holdsHere("p45-1")).toBe(false);
    expect(projects.projects.get("p45-1")!.worked).toBe(false);
    projects.closed("p45-1", "cli");
    await runStep(app, projects, "p45-1", "Push");
    expect(mock.cloud.convex.projects.get("p45-1")!.rev).toBe(2);
    await runStep(app, projects, "p45-1", "Release");
    expect(mock.cloud.convex.locks.has("p45-1")).toBe(false);
    // Not held here (let go, or another computer's): refused, and the lock isn't taken for it.
    await expect(store.update("p45-1", "cloud", (project) => void (project.name = "y"), undefined, { background: "rescue" })).rejects.toBeInstanceOf(NotHeldHere);
    expect(mock.cloud.convex.locks.has("p45-1")).toBe(false);
  } finally {
    cleanup();
  }
});

test("an export asked here with no window open takes the lock nobody holds, so its renders land in the edit and go up; never another computer's (Dec 4, nightly-112: 5z2se's review link waited on `edit open`)", async () => {
  const { app, store, projects, cleanup } = setup("cloud-export-headless");
  const held = spyOn(cloudHooks, "held");
  try {
    const finished = newProject("p44-1", "Bodycam 5z2se", SETTINGS_1080);
    mock.cloud.convex.saveElsewhere(finished as unknown as Record<string, unknown>, "mandalorian #abcdefabcdef");
    // Here from an earlier look, let go since: nobody holds it, no window open.
    await open(app, "p44-1", "cli");
    projects.closed("p44-1", "cli");
    await runStep(app, projects, "p44-1", "Release");
    expect(projects.projects.get("p44-1")!.lock.kind).toBe("unknown");
    expect(projects.holdsHere("p44-1")).toBe(false);

    // The export (`edit export`, a review link) asks for its graphics: the lock is taken for it, and Edit's own work may
    // write it (a render placed), saved and pushed as any.
    await projects.askedHere("p44-1");
    expect(projects.projects.get("p44-1")!.lock.kind).toBe("held");
    expect(mock.cloud.convex.locks.get("p44-1")!.holder).toBe(projects.holder());
    expect(projects.holdsHere("p44-1")).toBe(true);
    await store.update("p44-1", "effects", (project) => void (project.name = "Bodycam 5z2se (key-37 placed)"), undefined, { background: true });
    expect(projects.status("p44-1")).toMatchObject({ dirty: true });
    // Kept while that work runs (an export waiting, a render), let go after it once pushed, worked on no longer.
    const entry = projects.projects.get("p44-1")!;
    expect(entry.step(clock() + 10_000, false, true)).toBe("Push");
    await runStep(app, projects, "p44-1", "Push");
    expect(mock.cloud.convex.projects.get("p44-1")!.rev).toBe(2);
    expect(entry.step(clock() + 10 * 60_000, false, true)).not.toBe("Release");
    expect(entry.step(clock() + 10 * 60_000, false, false)).toBe("Release");
    await runStep(app, projects, "p44-1", "Release");
    expect(projects.holdsHere("p44-1")).toBe(false);

    // Another computer editing it: never taken from them, and nothing of Edit's own writes it.
    mock.cloud.convex.lockFor("p44-1", "kenobi");
    await projects.askedHere("p44-1");
    expect(mock.cloud.convex.locks.get("p44-1")!.holder).toBe("kenobi");
    expect(projects.projects.get("p44-1")!.lock.kind).toBe("elsewhere");
    expect(projects.holdsHere("p44-1")).toBe(false);
  } finally {
    held.mockRestore();
    cleanup();
  }
});

test("deleting is refused while someone else edits it or the cloud can't be reached", async () => {
  const { app, store, projects, cleanup } = setup("cloud-delete");
  try {
    const id = store.create("Case", SETTINGS_1080).project.id;
    await runStep(app, projects, id, "Acquire");
    await runStep(app, projects, id, "Push");
    await runStep(app, projects, id, "Release");
    mock.cloud.convex.lockFor(id, "kenobi");
    await expect(remove(app, id)).rejects.toThrow("Can't delete it: kenobi is editing it.");
    mock.cloud.convex.locks.delete(id);
    const back = mock.useEnv({ EDIT_RELAY_URL: "http://127.0.0.1:9" });
    try {
      await expect(remove(app, id)).rejects.toThrow("Can't reach the cloud to delete it there too; try again when you're online.");
    } finally {
      back();
    }
    expect(await remove(app, id)).toBe(true);
    expect(projects.isCloud(id)).toBe(false);
    expect(mock.cloud.convex.projects.has(id)).toBe(false);
    // Only on this machine: nothing to do in the cloud.
    const local = store.create("Local", SETTINGS_1080).project.id;
    projects.forget(local);
    expect(await remove(app, local)).toBe(false);
  } finally {
    cleanup();
  }
});

test("the cloud routes: status, open and close, take over", async () => {
  const { app, store, projects, cleanup } = setup("cloud-routes");
  const router = baseRouter();
  routes(router);
  const call = async (method: string, path: string, body?: unknown) => {
    const response = (await respond(
      app,
      router,
      new Request(`http://127.0.0.1:7700${path}`, {
        method,
        headers: body === undefined ? { host: "localhost:7700" } : { host: "localhost:7700", "content-type": "application/json" },
        body: body === undefined ? undefined : JSON.stringify(body),
      }),
      null,
    ))!;
    const text = await response.text();
    return { status: response.status, body: (text.startsWith("{") ? JSON.parse(text) : { text }) as Record<string, unknown> };
  };
  try {
    const id = store.create("Case", SETTINGS_1080).project.id;
    const opened = await call("POST", `/api/projects/${id}/cloud/open`, { client: "ui-1" });
    expect(opened.body).toMatchObject({ cloud: true, lock: "held" });
    expect(mock.cloud.convex.locks.get(id)!.holder).toMatch(/^this-mac #[a-z0-9]{12}$/);
    const beat = await call("POST", `/api/projects/${id}/cloud/open`, { client: "ui-1", heartbeat: true });
    expect(beat.body.lock).toBe("held");
    expect((await call("GET", `/api/projects/${id}/cloud`)).body.cloud).toBe(true);
    expect((await call("GET", "/api/projects/nope/cloud")).body).toEqual({ cloud: false, on: true });
    expect(await call("POST", `/api/projects/${id}/cloud/close`, { client: "ui-1" })).toEqual({ status: 200, body: { ok: true } });
    expect(projects.projects.get(id)!.closing).toBe(true);
    const notCloud = await call("POST", "/api/projects/p9-9/cloud/takeover");
    expect(notCloud).toEqual({ status: 409, body: { error: "this isn't a cloud project" } });
    expect(await call("POST", "/api/projects/p9-9/cloud/upload")).toEqual({ status: 400, body: { error: "no such project" } });
    expect(await call("POST", "/api/projects/p9-9/cloud/open", { client: "ui-1" })).toEqual({ status: 404, body: { error: "no such project" } });
    // With no sign-in (and no EDIT_RELAY_TOKEN) the cloud is off.
    process.env.EDIT_RELAY_TOKEN = "";
    try {
      expect((await call("GET", "/api/projects/nope/cloud")).body).toEqual({ cloud: false, on: false });
    } finally {
      process.env.EDIT_RELAY_TOKEN = "cloud-token";
    }
  } finally {
    cleanup();
  }
});

test("no cloud attached: statuses are local", async () => {
  const fixture = fixtureHome("cloud-none");
  const router = baseRouter();
  routes(router);
  try {
    const response = (await respond(fixture.app, router, new Request("http://localhost:7700/api/projects/p1-1/cloud", { headers: { host: "localhost:7700" } }), null))!;
    expect(await response.json()).toEqual({ cloud: false, on: false });
    expect(await open(fixture.app, "p1-1", "ui")).toEqual({ cloud: false, on: false });
    expect(await remove(fixture.app, "p1-1")).toBe(false);
  } finally {
    fixture.cleanup();
  }
});

test("a project's \"Sign in to Edit\" clears on its next call that works; another error stays until what failed is done", () => {
  const entry = new Entry({ rev: 3, dirty: false });
  // Marc's Mac, Nov 18: a lock renewal refused during the sign-in's renewal, kept under Needs attention.
  entry.failed("Sign in to Edit (this relay answers signed-in people only). (401)", 1_000);
  expect(entry.note).not.toBeNull();
  entry.succeeded();
  expect(entry.note).toBeNull();
  entry.failed("the project file is too big (413)", 2_000);
  entry.succeeded();
  expect(entry.note).toEqual({ kind: "error", message: "the project file is too big (413)" });
});

test("a lapsed own lock stays marked lapsed until re-acquired or taken elsewhere (PR #14)", () => {
  const entry = new Entry({ rev: 1, dirty: false });
  expect(entry.lapsed).toBe(false);
  entry.acquired("tok-1", 1_000);
  expect(entry.lapsed).toBe(false);
  entry.forgetLock();
  expect(entry.lapsed).toBe(true);
  // Re-acquiring clears lapsed after caller observed it was ours.
  entry.acquired("tok-2", 2_000);
  expect(entry.lapsed).toBe(false);
  // Taken elsewhere or released clears lapsed so a later acquire counts as a takeover.
  entry.forgetLock();
  entry.elsewhere("other-mac", 3_000);
  expect(entry.lapsed).toBe(false);
  entry.forgetLock();
  entry.released();
  expect(entry.lapsed).toBe(false);
});

