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
const title = 'Smoke ' + runId;
const renamed = 'Renamed ' + title;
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
    slowMo: 250,
    args: ['--enable-unsafe-webgpu', '--use-gl=angle', '--use-angle=swiftshader', '--enable-unsafe-swiftshader'],
  });
  const frames = fs.mkdtempSync(path.join(home, 'smoke-frames-'));
  let recording;
  let finished = false;
  const times = [];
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
    // Capture only the test page, hiding account badges and other projects. Keep real elapsed time,
    // including pauses and failures, even when the M1 drops frames under load.
    async function capture() {
      const mask = [
        page.locator('aside > div > div:first-child, header img, [title^="Started by "]'),
      ];
      while (!finished && page.url() === projectURL) {
        const file = path.join(frames, times.length + '.jpg');
        try {
          await editor.screenshot({ path: file, quality: 80, mask, maskColor: '#151515', timeout: 2000 });
          times.push(performance.now());
        } catch (error) {
          if (page.isClosed()) break;
          diagnostics.missedFrames = (diagnostics.missedFrames || 0) + 1;
        }
        await delay(75);
      }
    }
    async function edits() {
      const tab = button('Edits');
      await tab.click();
      await button('New edit').waitFor();
    }

    step = 'open Edits and New edit';
    await page.goto(origin, { waitUntil: 'domcontentloaded' });
    await edits();
    await button('New edit').click();
    const form = page.locator('form').filter({ has: page.getByRole('heading', { name: 'New edit', exact: true }) });
    step = 'choose existing channel';
    await form.locator('button[data-option], button[data-group]').first().waitFor();
    let options = form.locator('button[data-option]');
    if (await options.count() === 0) await form.locator('button[data-group]').first().click();
    await options.first().click();
    assert.equal(await options.first().getAttribute('aria-pressed'), 'true');

    step = 'create blank edit';
    const paste = form.getByText('Paste a Doc instead', { exact: true });
    const field = form.getByPlaceholder('What the video is called');
    await field.or(paste).first().waitFor();
    if (await paste.isVisible()) await paste.click();
    await field.fill(title);
    await form.getByRole('button', { name: 'Create', exact: true }).click();
    await page.waitForURL((url) => url.origin === origin && /^\/p\/[\w-]+\/?$/.test(url.pathname));
    const projectURL = page.url();
    await titleInput(title).waitFor();
    console.log('Created blank edit and opened editor:', title);
    recording = capture();
    diagnostics.webGPU = await page.evaluate(async () => {
      const adapter = await navigator.gpu?.requestAdapter();
      return adapter ? { vendor: adapter.info.vendor, architecture: adapter.info.architecture } : null;
    });
    console.log('Offscreen graphics requested SwiftShader software rendering');
    await delay(1000);

    step = 'rename via editor header and wait for save';
    const saved = page.waitForResponse((response) =>
      response.url() === origin + '/api/projects/' + new URL(projectURL).pathname.split('/')[2] &&
      response.request().method() === 'PUT', { timeout: 15000 });
    await Promise.all([saved, (async () => {
      await titleInput(title).fill(renamed);
      await editor.locator('header input:focus').press('Enter');
    })()]);
    assert((await saved).ok(), 'Rename save failed');
    await titleInput(renamed).waitFor();

    step = 'reload the same editor';
    await page.reload({ waitUntil: 'domcontentloaded' });
    assert.equal(page.url(), projectURL);
    await titleInput(renamed).waitFor();
    console.log('Renamed through the editor header and verified the same URL and title after reload:', projectURL);
    await delay(1500);
    finished = true;
    await recording;

    step = 'observe the disposable edit in Home search';
    await button('All projects').click();
    await edits();
    const search = page.getByPlaceholder('Search everything by name…');
    await search.fill(runId);
    const foundOnHome = await row(renamed).waitFor({ timeout: 5000 }).then(() => true, (error) => {
      if (error.name !== 'TimeoutError') throw error;
      return false;
    });
    // byPerson() omits the person flag under WebDriver. TestProjects hides those edits.
    if (foundOnHome) console.warn('Unexpected: Home listed an automated test edit');
    else console.log('Test edit hidden on Home as expected');

    if (process.argv.includes('--cleanup') && foundOnHome) {
      step = 'delete verified disposable project from this dev home';
      await row(renamed).click({ button: 'right' });
      await page.getByRole('menuitem', { name: 'Delete…', exact: true }).click();
      await page.getByText('Delete “' + renamed + '”?', { exact: true }).waitFor();
      if (await button('Delete project').isVisible()) {
        await button('Delete project').click();
        await row(renamed).waitFor({ state: 'hidden' });
        console.log('Deleted disposable project locally');
      } else {
        await page.keyboard.press('Escape');
        console.log('Disposable project retained because deletion would affect cloud data');
      }
    }

    assert(!foundOnHome, 'Automated edits should stay hidden on Home');
    assert.equal(diagnostics.pageErrors, 0, 'Uncaught UI exceptions');
  } finally {
    finished = true;
    await recording;
    await browser.close();
    try {
      if (times.length > 0) {
        const list = times.map((at, i) => 'file ' + i + '.jpg\nduration ' + ((times[i + 1] ?? at + 250) - at) / 1000);
        fs.writeFileSync(path.join(frames, 'frames.txt'), list.join('\n') + '\nfile ' + (times.length - 1) + '.jpg\n');
        execFileSync('ffmpeg', ['-nostdin', '-v', 'error', '-f', 'concat', '-i', 'frames.txt',
          '-vf', 'fps=15', '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', output],
          { cwd: frames, stdio: 'inherit' });
        console.log('Review recording before sharing:', output);
      } else if (recording) {
        throw new Error('No frames captured');
      }
    } finally {
      fs.rmSync(frames, { recursive: true, force: true });
    }
  }
}

main().catch((error) => {
  // Playwright errors can embed user data in locator traces. Share only the failed step.
  console.error('Smoke failed at ' + step + ' (' + error.name + '). Disposable title: ' + title);
  process.exitCode = 1;
}).finally(() => console.log('Browser diagnostics:', JSON.stringify(diagnostics)));
