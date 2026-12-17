#!/usr/bin/env node
// Node 22+, playwright-core 1.64.1, T3 Chrome Headless Shell, and ffmpeg.
// Set EDIT_SMOKE_CHROME and EDIT_SMOKE_PLAYWRIGHT to override discovery.
const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const { randomUUID } = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');

const home = path.resolve(path.join(os.homedir(), '.edit-verify'));
const port = 17700;
const origin = 'http://127.0.0.1:' + port;
const t3 = path.join(os.homedir(), '.t3');
const latest = (dir) => fs.existsSync(dir)
  ? fs.readdirSync(dir).sort((a, b) => b.localeCompare(a, undefined, { numeric: true }))
  : [];
const playwright = process.env.EDIT_SMOKE_PLAYWRIGHT
  || latest(path.join(t3, 'runtime/versions'))
    .map((v) => path.join(t3, 'runtime/versions', v, 'node_modules/playwright-core'))
    .find((candidate) => fs.existsSync(candidate))
  || 'playwright-core';
const platform = (process.platform === 'darwin' ? 'mac' : process.platform) + '-' + (process.arch === 'x64' ? 'x64' : process.arch);
const chromeDir = path.join(t3, 'tools/chrome-headless-shell', platform);
const chrome = process.env.EDIT_SMOKE_CHROME
  || latest(chromeDir).map((v) => path.join(chromeDir, v, 'chrome-headless-shell')).find((candidate) => fs.existsSync(candidate));

function verifyServer() {
  assert(Number.isInteger(port) && port >= 1024 && port <= 65535, 'Invalid dev port');
  const running = JSON.parse(fs.readFileSync(path.join(home, 'logs/running.json'), 'utf8'));
  assert.equal(running.port, port);
  assert(Number.isInteger(running.pid) && running.pid > 1);
  const listeners = execFileSync('lsof', ['-nP', '-a', '-p', String(running.pid), '-iTCP:' + port, '-sTCP:LISTEN', '-Fn'], { encoding: 'utf8' });
  assert(listeners.split('\n').includes('n127.0.0.1:' + port), 'Recorded PID must own the loopback listener');
  const environment = process.platform === 'linux'
    ? fs.readFileSync('/proc/' + running.pid + '/environ', 'utf8')
    : execFileSync('ps', ['eww', '-p', String(running.pid), '-o', 'command='], { encoding: 'utf8' });
  const words = environment.split(/[\s\0]+/);
  assert(words.includes('EDIT_TRIALS=1') && words.includes('EDIT_HOME=' + home), 'Wrong server home or trial mode');
  const relay = words.find((word) => word.startsWith('EDIT_RELAY_URL='));
  assert(relay === 'EDIT_RELAY_URL=https://edit-relay-dev.sphe-g-personal.workers.dev', 'Wrong relay');
  execFileSync(path.join(home, 'bin/edit'), ['--home', home, '--port', String(port), 'whoami'], { stdio: 'ignore', timeout: 10000 });
}

const runId = new Date().toISOString().replace(/[:.]/g, '-') + '-' + randomUUID().slice(0, 8);
const title = 'Midnight Express';
const renamed = 'The Last Train Home · ' + runId.slice(-6);
const output = path.join(home, 'edit-' + runId + '.mp4');

let step = 'verify dev server and CLI sign-in';
const diagnostics = { warnings: 0, consoleErrors: 0, pageErrors: 0, sameOriginHTTP: {}, failedRequests: 0 };
async function main() {
  verifyServer();
  step = 'launch T3 Chromium';
  assert(chrome, 'Set EDIT_SMOKE_CHROME to T3 Chrome Headless Shell');
  // These flags apply only to the disposable offscreen browser.
  const browser = await require(playwright).chromium.launch({
    executablePath: chrome,
    headless: true,

    args: ['--enable-unsafe-webgpu', '--use-gl=angle', '--use-angle=swiftshader', '--enable-unsafe-swiftshader'],
  });
  const frames = fs.mkdtempSync(path.join(home, 'smoke-frames-'));
  let recording;
  let finished = false;
  const times = [], clicks = [];
  try {
    const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
    page.setDefaultTimeout(15000);
    page.on('console', (message) => {
      if (message.type() === 'warning') diagnostics.warnings++;
      if (message.type() === 'error') diagnostics.consoleErrors++;
    });
    page.on('pageerror', () => diagnostics.pageErrors++);
    page.on('requestfailed', (request) => {
      if (request.failure()?.errorText !== 'net::ERR_ABORTED') diagnostics.failedRequests++;
    });
    page.on('response', (response) => {
      if (response.status() < 400 || new URL(response.url()).origin !== origin) return;
      diagnostics.sameOriginHTTP[response.status()] = (diagnostics.sameOriginHTTP[response.status()] || 0) + 1;
    });

    const button = (name) => page.getByRole('button', { name, exact: true });
    const row = (name) => page.getByRole('row').filter({ has: page.getByText(name, { exact: true }) });
    const editor = page.locator('.editor-root');
    const titleInput = (name) => editor.locator('header input').and(page.getByTitle(name, { exact: true }));
    // Keep the masks in this disposable page between captures. Reapplying them
    // on every frame can stall Chrome and make clicks appear early.
    const style = `
      aside > div > div:first-child, header img, [title^="Started by "],
      [aria-label="Your account"] { visibility:hidden !important }
      [role="row"] > *, form [class*="max-h-[248px]"] > button > *,
      form div:has(> label input[placeholder="Search the scripts"]) > div:first-child > span:last-child,
      form :is([data-option], [data-group], [data-back]) > * { visibility:hidden !important }
      form { counter-reset: channel }
      form :is([data-option], [data-group]) { position:relative; counter-increment:channel }
      form :is([data-option], [data-group])::after {
        content:"Channel " counter(channel, decimal-leading-zero);
        position:absolute; left:16px; font-weight:500; font-size:13px
      }
      form [class*="max-h-[248px]"] > button { position:relative }
      form [class*="max-h-[248px]"] > button::after {
        content:""; position:absolute; left:14px; width:42%; height:8px; border-radius:6px; background:#27272a
      }
    `;
    await page.addInitScript(css => {
      document.addEventListener('DOMContentLoaded', () => {
        const mask = document.createElement('style');
        mask.textContent = css;
        document.head.append(mask);
      }, { once: true });
    }, style);
    async function capture() {
      while (!finished && new URL(page.url()).origin === origin) {
        try {
          const file = path.join(frames, times.length + '.jpg');
          await page.screenshot({ path: file, type: 'jpeg', quality: 94, timeout: 5000 });
          times.push(performance.now());
        } catch {
          if (page.isClosed()) break;
          diagnostics.missedFrames = (diagnostics.missedFrames || 0) + 1;
        }
        await delay(32);
      }
    }
    async function click(target, hold = 860) {
      await target.scrollIntoViewIfNeeded();
      await delay(520);
      await target.hover();
      await delay(140);
      const box = await target.boundingBox();
      assert(box);
      clicks.push({ at: performance.now(), x: box.x + box.width / 2, y: box.y + box.height / 2, hold });
      await target.click();
      await delay(350);
    }
    async function edits() {
      const tab = button('Edits');
      await tab.click();
      await button('New edit').waitFor();
    }

    step = 'open Edits and New edit';
    await page.goto(origin, { waitUntil: 'domcontentloaded' });
    await edits();
    const setup = await page.evaluate(async () => (await fetch('/api/setup')).json());
    assert(setup.checks.find(check => check.id === 'chrome')?.ok, 'Chrome unavailable for research');
    recording = capture();
    step = 'capture opening frames';
    const openingDeadline = performance.now() + 12000;
    while (!times.length && performance.now() < openingDeadline) await delay(100);
    assert(times.length, "Missing opening frames");
    await delay(800);
    await click(button('New edit'));
    const form = page.locator('form').filter({ has: page.getByRole('heading', { name: 'New edit', exact: true }) });
    step = 'choose existing channel';
    await form.locator('button[data-option], button[data-group]').first().waitFor();
    let options = form.locator('button[data-option]');
    if (await options.count() === 0) await click(form.locator('button[data-group]').first());
    await click(options.first());
    assert.equal(await options.first().getAttribute('aria-pressed'), 'true');

    step = 'create blank edit';
    const paste = form.getByText('Paste a Doc instead', { exact: true });
    const field = form.getByPlaceholder('What the video is called');
    await field.or(paste).first().waitFor();
    if (await paste.isVisible()) await click(paste);
    await click(field, 1900);
    await page.keyboard.type(title, { delay: 80 });
    await click(form.getByRole('button', { name: 'Create', exact: true }));
    await page.waitForURL((url) => url.origin === origin && /^\/p\/[\w-]+\/?$/.test(url.pathname));
    const projectURL = page.url();
    await titleInput(title).waitFor();
    console.log('Created blank edit and opened editor:', title);
    diagnostics.webGPU = await page.evaluate(async () => {
      const adapter = await navigator.gpu?.requestAdapter();
      return adapter ? { vendor: adapter.info.vendor, architecture: adapter.info.architecture } : null;
    });
    assert(diagnostics.webGPU, "No WebGPU adapter");
    await delay(1000);

    step = 'rename via editor header and wait for save';
    async function expectSave(action, name) {
      const [saved] = await Promise.all([
        page.waitForResponse(response => response.url() === origin + '/api/projects/' +
          new URL(projectURL).pathname.split('/')[2] && response.request().method() === 'PUT' &&
          response.request().postData()?.includes(name)),
        action(),
      ]);
      assert(saved.ok(), 'Project save failed');
      await titleInput(name).waitFor();
      await delay(600);
    }
    await click(titleInput(title), 2800);
    await page.keyboard.press('ControlOrMeta+a');
    await page.keyboard.type(renamed, { delay: 73 });
    await expectSave(() => page.keyboard.press('Enter'), renamed);

    step = 'undo and redo the rename';
    await expectSave(() => click(page.getByRole('button', { name: /^Undo / })), title);
    await expectSave(() => click(page.getByRole('button', { name: /^Redo / })), renamed);
    await delay(700);

    step = 'reload the same editor';
    await page.reload({ waitUntil: 'domcontentloaded' });
    assert.equal(page.url(), projectURL);
    await titleInput(renamed).waitFor();
    console.log('Renamed through the editor header and verified the same URL and title after reload:', projectURL);
    await delay(1500);
    assert.equal(await page.getByText(/couldn.t draw this frame/i).count(), 0, 'Preview failed');
    finished = true;
    await recording;

    step = 'observe the disposable edit in Home search';
    await button('All projects').click();
    await edits();
    const search = page.getByPlaceholder('Search everything by name…');
    await search.fill(renamed);
    const foundOnHome = await row(renamed).waitFor({ timeout: 5000 }).then(() => true, (error) => {
      if (error.name !== 'TimeoutError') throw error;
      return false;
    });
    // byPerson() omits the person flag under WebDriver. TestProjects hides those edits.
    if (foundOnHome) console.warn('Unexpected: Home listed an automated test edit');
    else console.log('Test edit hidden on Home as expected');

    assert(!foundOnHome, 'Automated edits should stay hidden on Home');
    assert.equal(diagnostics.pageErrors, 0, 'Uncaught UI exceptions');
  } finally {
    finished = true;
    await recording;
    try {
      if (times.length > 0) {
        await require('./demo.cjs')(browser, frames, times, clicks, output);
        console.log('Review recording before sharing:', output);
      } else if (recording) {
        throw new Error('No frames captured');
      }
    } finally {
      await browser.close();
      fs.rmSync(frames, { recursive: true, force: true });
    }
  }
}

main().catch((error) => {
  // Playwright errors can embed user data in locator traces. Share only the failed step.
  console.error('Smoke failed at ' + step + ' (' + error.name + '). Disposable title: ' + title);
  process.exitCode = 1;
}).finally(() => console.log('Browser diagnostics:', JSON.stringify(diagnostics)));
