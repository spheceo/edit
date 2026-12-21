// Home's layout audit (the user, Oct 31: "ensure on this new dashboard we have
// zero ui issues like this"): every place in the sidebar, Mine and Everyone,
// at Edit's window widths (960 px at the least) in headless Chrome against
// `just dev`. Per row: as many cells as the table has columns, one line, no
// cell over the next, nothing outside its cell, a name at least 240 px; the
// sidebar's items, the header and the toolbar; a row's menus and their
// submenus inside the window and beside each other. One of your edits is
// marked done first and moved back at the end. Screenshots go to OUT.
//
//   bun scripts/home-audit.ts            (HOME_UI=https://localhost:5173 HOME_API=http://localhost:7700 OUT=/tmp/home-audit)
//
// HOME_WIDTHS narrows the widths (scripts/acceptance.ts: 1440,960, against a
// fresh server). Signed out, nothing is marked done: the layouts are audited as
// they are (HOME_SIGN_IN=skip tells the page sign-in isn't needed).
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const CHROME = process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const WIDTHS = (process.env.HOME_WIDTHS ?? "1600,1440,1280,1100,960").split(",").map(Number);
const BASE = process.env.HOME_UI ?? "https://localhost:5173";
const API = process.env.HOME_API ?? "http://localhost:7700";
const API_PORT = Number(new URL(API).port || 80);
function apiHeaders(extra: Record<string, string> = {}): Record<string, string> {
  const homes = process.env.EDIT_HOME ? [process.env.EDIT_HOME] : [join(homedir(), ".edit-dev"), join(homedir(), ".edit")];
  for (const dir of homes) {
    try {
      const mark = JSON.parse(readFileSync(join(dir, "logs", "running.json"), "utf8")) as { token?: unknown; port?: unknown };
      if (typeof mark.token === "string" && mark.token !== "" && (mark.port === undefined || mark.port === API_PORT)) {
        return { host: "localhost:7700", "x-edit-token": mark.token, ...extra };
      }
    } catch {}
  }
  return { host: "localhost:7700", ...extra };
}
const OUT = process.env.OUT ?? "/tmp/home-audit";
const PROFILE = `${OUT}/profile`;
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
await Bun.$`mkdir -p ${OUT}`;
const chrome = Bun.spawn([CHROME, "--headless=new", "--remote-debugging-port=9339", "--ignore-certificate-errors", `--user-data-dir=${PROFILE}`, "--window-size=1600,1000", "about:blank"], { stdout: "ignore", stderr: "ignore" });
type Target = { type: string; webSocketDebuggerUrl: string };
let page: Target | undefined;
for (let tries = 0; tries < 150 && !page; tries++) {
  const targets = await fetch("http://127.0.0.1:9339/json").then(res => res.json() as Promise<Target[]>, () => []);
  page = targets.find(t => t.type === "page");
  if (!page) await sleep(100);
}
if (!page) {
  chrome.kill();
  throw new Error("Chrome didn't open a page for Home");
}
const ws = new WebSocket(page.webSocketDebuggerUrl);
await new Promise((r) => (ws.onopen = r));
let next = 0;
const pending = new Map<number, (v: any) => void>();
const pageErrors: string[] = [];
ws.onmessage = (event) => {
  const m = JSON.parse(String(event.data));
  if (m.id !== undefined) {
    pending.get(m.id)?.(m);
    pending.delete(m.id);
  }
  if (m.method === "Fetch.requestPaused") void noSignIn(m.params.requestId);
  if (m.method === "Runtime.exceptionThrown") pageErrors.push(JSON.stringify(m.params.exceptionDetails).slice(0, 300));
};
const send = (method: string, params: Record<string, unknown> = {}) => new Promise<any>((resolve, reject) => {
  const id = ++next;
  const timer = setTimeout(() => {
    pending.delete(id);
    reject(new Error(`Chrome didn't answer ${method} within 30 seconds`));
  }, 30_000);
  pending.set(id, message => { clearTimeout(timer); resolve(message); });
  ws.send(JSON.stringify({ id, method, params }));
});
await send("Page.enable"); await send("Runtime.enable");
// HOME_SIGN_IN=skip (a signed-out server's, scripts/acceptance.ts): the page is told sign-in isn't needed, so Home shows.
async function noSignIn(requestId: string) {
  const { body, base64Encoded } = (await send("Fetch.getResponseBody", { requestId })).result;
  const account = JSON.parse(base64Encoded ? Buffer.from(body, "base64").toString() : body);
  account.required = false;
  await send("Fetch.fulfillRequest", { requestId, responseCode: 200, responseHeaders: [{ name: "content-type", value: "application/json" }], body: Buffer.from(JSON.stringify(account)).toString("base64") });
}
if (process.env.HOME_SIGN_IN === "skip") await send("Fetch.enable", { patterns: [{ urlPattern: "*/api/account", requestStage: "Response" }] });
const js = async (expression: string) => {
  const answer = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (answer.result?.exceptionDetails) throw new Error(`${expression.slice(0, 60)}: ${JSON.stringify(answer.result.exceptionDetails).slice(0, 300)}`);
  return answer.result?.result?.value;
};
// Let React commit, then wait for fonts and short transitions before measuring or taking a
// screenshot. Poll from outside the page: headless Chrome can stop delivering animation frames.
async function painted() {
  if (await js("document.hidden")) await send("Page.bringToFront");
  for (let tries = 0; tries < 50; tries++) {
    await sleep(50);
    if (await js(`!document.hidden && document.fonts.status === "loaded" && !document.getAnimations().some(a =>
      a.playState === "running" && a.effect?.getComputedTiming().endTime <= 500)`)) return;
  }
  throw new Error("Home's fonts and transitions didn't settle");
}
const size = async (width: number) => { await send("Emulation.setDeviceMetricsOverride", { width, height: 900, deviceScaleFactor: 1, mobile: false }); await painted(); };
const shot = async (name: string) => { const { result } = await send("Page.captureScreenshot", { format: "png" }); await Bun.write(`${OUT}/${name}.png`, Buffer.from(result.data, "base64")); };
const post = (body: unknown) => fetch(`${API}/api/later`, { method: "POST", headers: apiHeaders({ "content-type": "application/json" }), body: JSON.stringify(body) });

// One of the signed-in person's own edits in Done (Done is the team's: never a teammate's, never one already there).
const projects = (await (await fetch(`${API}/api/projects`, { headers: apiHeaders() })).json()) as { projects: { id: string; name: string; subtitles?: boolean; created_by?: { sub?: string } | null }[] };
const taken = new Set(((await (await fetch(`${API}/api/later`, { headers: apiHeaders() })).json()) as { entries: { key: string }[] }).entries.map((e) => e.key));
const inCloud = ((await (await fetch(`${API}/api/cloud/projects`, { headers: apiHeaders() })).json()) as { projects?: { id: string; created_by?: { sub?: string } | null }[] }).projects ?? [];
const me = ((await (await fetch(`${API}/api/account`, { headers: apiHeaders() })).json()) as { person?: { sub?: string } }).person?.sub ?? "";
const mine = (p: { created_by?: { sub?: string } | null }) => me !== "" && p.created_by?.sub === me;
const edits = [...new Set([...projects.projects, ...inCloud].filter(mine).map((p) => `edit:${p.id}`))].filter((key) => !taken.has(key));
const signedIn = me !== "";
if (signedIn && edits.length < 1) throw new Error("the audit needs one of your edits not in Done");
if (!signedIn) console.log("signed out: nothing marked done");
const doneKey = signedIn ? edits[0]! : null;
if (doneKey !== null) console.log("done", doneKey, (await post({ key: doneKey, done: true })).status);

const AUDIT = `(() => {
  const problems = [];
  const r = (el) => el.getBoundingClientRect();
  const visible = (el) => getComputedStyle(el).display !== "none" && getComputedStyle(el).position !== "absolute";
  const clips = (el, stop) => { for (let at = el.parentElement; at && at !== stop; at = at.parentElement) { const s = getComputedStyle(at); if (s.overflow !== "visible" || s.overflowX !== "visible") return true; } return false; };
  const label = (el) => (el.innerText || el.textContent || "").replace(/\\s+/g, " ").trim().slice(0, 50);
  const table = document.querySelector('main [role="table"]');
  if (table) {
    const tracks = getComputedStyle(table).gridTemplateColumns.split(" ").length;
    const nameWidth = parseFloat(getComputedStyle(table).gridTemplateColumns.split(" ")[0]);
    if (nameWidth < 240) problems.push("name column squeezed to " + Math.round(nameWidth) + "px");
    const rows = [...table.querySelectorAll('[role="row"]')];
    for (const row of rows) {
      const cells = [...row.children].filter(visible).filter((c) => !c.classList.contains("contents"));
      const name = label(cells[0] ?? row);
      if (cells.length !== tracks) problems.push("cells " + cells.length + "≠" + tracks + ": " + name);
      const rb = r(row);
      if (rb.height > 72) problems.push("tall row " + Math.round(rb.height) + "px: " + name);
      for (let i = 0; i < cells.length; i++) {
        const cb = r(cells[i]);
        if (cb.top < rb.top - 1 || cb.bottom > rb.bottom + 1) problems.push("cell off its row: " + name + " [" + i + "]");
        if (i + 1 < cells.length && cb.right > r(cells[i + 1]).left + 1) problems.push("cell over the next: " + name + " [" + i + "] " + Math.round(cb.right - r(cells[i + 1]).left) + "px");
        for (const inner of cells[i].querySelectorAll("*")) {
          if (!visible(inner) || clips(inner, cells[i])) continue;
          const ib = r(inner);
          if (ib.width === 0) continue;
          if (ib.left < cb.left - 1 || ib.right > cb.right + 1) { problems.push("spills out of its cell: " + name + " [" + i + "] '" + label(inner) + "' by " + Math.round(Math.max(cb.left - ib.left, ib.right - cb.right)) + "px"); break; }
        }
      }
    }
  }
  for (const item of document.querySelectorAll("aside nav button")) {
    const b = r(item);
    for (const inner of item.querySelectorAll("*")) { const ib = r(inner); if (ib.width && (ib.right > b.right + 1 || ib.left < b.left - 1)) problems.push("sidebar item spills: " + label(item)); }
    const text = item.querySelector("span.truncate");
    if (text && text.scrollWidth > text.clientWidth + 1) problems.push("sidebar label cut: " + label(item));
  }
  const h1 = document.querySelector("main header h1"), buttons = document.querySelector("main header h1 + div");
  if (h1 && buttons && r(h1).right > r(buttons).left + 1) problems.push("header title under its buttons");
  const search = document.querySelector('main input[placeholder^="Search"]')?.closest("label");
  const pills = search?.nextElementSibling;
  if (search && pills && r(search).right > r(pills).left + 1) problems.push("search under the pills");
  if (document.documentElement.scrollWidth > innerWidth + 1) problems.push("page scrolls sideways");
  const island = document.querySelector("main > div.overflow-y-auto");
  if (island && island.scrollWidth > island.clientWidth + 1) problems.push("list scrolls sideways by " + (island.scrollWidth - island.clientWidth) + "px");
  return problems;
})()`;
// The sidebar's places (prototype C, Nov 2), and a place's stages as the steps over its list ("Edits/Editing").
const VIEWS = ["Ideas", "Ideas/Drafts", "Ideas/On the board", "Thumbnails", "Scripts", "Scripts/Importing", "Scripts/Ready to script", "Scripts/Scripting", "Scripts/Ready to edit", "Edits", "Edits/Editing", "Edits/In review", "Edits/Subtitled", "Exports", "Done"];
// The sidebar's rows, and the foot's Exports and Done card (outside its nav since Nov 2).
const navPlace = (text: string) => js(`(() => { const b = [...document.querySelectorAll("aside button")].find((x) => [...x.querySelectorAll("span")].some((one) => one.textContent.trim() === ${JSON.stringify(text)})); b?.click(); return !!b; })()`);
const navStep = (text: string) => js(`(() => { const b = [...document.querySelectorAll("main button")].find((x) => x.firstChild?.textContent?.trim() === ${JSON.stringify(text)} && !x.disabled); b?.click(); return !!b; })()`);
const nav = async (view: string) => {
  const [place, step] = view.split("/") as [string, string | undefined];
  if (!(await navPlace(place))) return false;
  if (step === undefined) return true;
  await painted();
  return navStep(step);
};
const pill = (text: string) => js(`[...document.querySelectorAll("main button")].find((b) => b.textContent.trim() === ${JSON.stringify(text)})?.click()`);
const setSearch = (text: string) => js(`(() => { const el = document.querySelector('main input[placeholder^="Search"]'); Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(el, ${JSON.stringify(text)}); el.dispatchEvent(new Event("input", { bubbles: true })); return true; })()`);
let total = 0;
const report = (where: string, problems: string[]) => { const unique = [...new Set(problems)]; total += unique.length; if (unique.length) console.log(`✗ ${where}\n   ` + unique.slice(0, 8).join("\n   ") + (unique.length > 8 ? `\n   … ${unique.length - 8} more` : "")); };
try {
  await size(1600);
  await send("Page.navigate", { url: `${BASE}/` });
  const ready = 'document.readyState === "complete" && !!document.querySelector("aside button") && !!document.querySelector("main h1")';
  for (let tries = 0; tries < 150 && !(await js(ready)); tries++) await sleep(100);
  if (!(await js(ready))) throw new Error("Home didn't load its sidebar and title");
  await painted();
  let checked = 0;
  for (const width of WIDTHS) {
    await size(width);
    for (const mode of ["Mine", "Everyone"]) {
      await pill(mode);
      await painted();
      for (const view of VIEWS) {
        if (!(await nav(view))) continue;
        await painted();
        report(`${width} ${mode} ${view}`, await js(AUDIT));
        checked++;
        if ((width === 1440 || width === 960) && ["Exports", "Ideas", "Scripts", "Edits", "Edits/Subtitled", "Thumbnails", "Done"].includes(view)) await shot(`${width}-${mode}-${view.replace(/[ /]/g, "-")}`);
        if ((width === 1440 || width === 960) && view === "Done") {
          const at = await js(`(() => { const row = document.querySelectorAll('main [role="table"] [role="row"]')[1]; if (!row) return null; const b = row.getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2]; })()`);
          if (at) { await send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at[0], y: at[1] }); await painted(); await shot(`${width}-${mode}-Done-hover`); await send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 5, y: 5 }); }
        }
      }
      await setSearch("cop"); await painted();
      report(`${width} ${mode} search`, await js(AUDIT)); checked++;
      await setSearch(""); await painted();
    }
  }
  console.log(`checked ${checked} layouts`);
  // Menus: the ⋯ of a row of each kind (a submenu, Category, opened where it has one), inside the window and beside each other.
  await size(Math.min(...WIDTHS));
  await pill("Everyone");
  for (const view of ["Edits/Editing", "Scripts/Ready to edit", "Ideas", "Done", "Edits"]) {
    await nav(view); await painted();
    const count = await js(`document.querySelectorAll('main [role="table"] [role="row"]').length - 1`);
    for (const index of [1, count]) {
      if (index < 1 || index > count) continue; // an empty list has no rows
      await js(`(() => { const row = [...document.querySelectorAll('main [role="table"] [role="row"]')][${index}]; row.scrollIntoView({ block: "center" }); return true; })()`);
      await painted();
      await js(`[...[...document.querySelectorAll('main [role="table"] [role="row"]')][${index}].querySelectorAll("button")].find((b) => b.title === "More")?.click()`);
      await painted();
      const sub = await js(`(() => { const b = [...document.querySelectorAll("[data-menu] button")].find((x) => /^Category/.test(x.textContent.trim())); if (!b) return null; b.click(); return true; })()`);
      await painted();
      const problems = await js(`(() => {
        const out = []; const panels = [...document.querySelectorAll("[data-menu]")].map((p) => p.getBoundingClientRect());
        if (!panels.length) out.push("no menu");
        for (const p of panels) if (p.left < 0 || p.top < 0 || p.right > innerWidth || p.bottom > innerHeight) out.push("menu off the window");
        if (panels.length === 2 && panels[0].left < panels[1].right - 1 && panels[1].left < panels[0].right - 1) out.push("submenu over its menu");
        return out; })()`);
      report(`menu ${view} row ${index}${sub ? " + Category" : ""}`, problems);
      await send("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", windowsVirtualKeyCode: 27 });
      await send("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", windowsVirtualKeyCode: 27 });
      await painted();
    }
  }
  console.log(total === 0 ? "NO PROBLEMS" : `${total} problems`);
  process.exitCode = total === 0 ? 0 : 1;
} catch (error) {
  console.log("FAIL", (error as Error).message);
  process.exitCode = 1;
} finally {
  // Moved back out of Done even across a server restart (the dev server restarts on any saved file): tried for a minute.
  for (const key of doneKey !== null ? [doneKey] : []) {
    for (let tries = 0; tries < 20; tries++) {
      const answer = await post({ key, back: true }).catch(() => null);
      if (answer?.ok) break;
      await sleep(3000);
    }
  }
  const left = await fetch(`${API}/api/later`, { headers: apiHeaders() }).then((r) => r.json() as Promise<{ entries: { key: string }[] }>).catch(() => null);
  console.log("left in Done:", left === null ? "(the server didn't answer)" : JSON.stringify(left.entries.map((e) => e.key)));
  if (pageErrors.length) console.log("page errors:\n" + pageErrors.join("\n"));
  chrome.kill();
  process.exit(process.exitCode ?? 0);
}
