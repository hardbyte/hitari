// Uses each part of the website in a browser, on a desktop, on a phone and with reduced motion, and
// checks its links to this repository. It needs playwright-core, and Chrome or the browser at $CHROME.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { extname, join } from 'node:path';

const { chromium } = createRequire(join(process.cwd(), 'x.js'))(process.env.PLAYWRIGHT ?? 'playwright-core');
const root = new URL('../../', import.meta.url).pathname, site = join(root, 'site');
const html = readFileSync(join(site, 'index.html'), 'utf8');

// GitHub's own anchors: lower case, without punctuation, and with dashes for spaces.
const anchors = file => [...readFileSync(file, 'utf8').matchAll(/^#+ (.*)$/gm)].map(m => m[1].toLowerCase().replace(/[^\p{L}\p{N} _-]/gu, '').replaceAll(' ', '-'));
for (const [, link] of html.matchAll(/(?:href|src)="([^"]+)"/g)) {
  const [, file, anchor] = link.match(/^https:\/\/github\.com\/hardbyte\/hitari\/blob\/main\/([^#]+)#?(.*)$/) ?? [];
  if (file) {
    assert(existsSync(join(root, file)), `${link}: no such file`);
    if (anchor) assert(anchors(join(root, file)).includes(anchor), `${link}: no such heading`);
  } else if (link.startsWith('#')) assert(html.includes(`id="${link.slice(1)}"`), `${link}: no such part`);
  else if (!link.startsWith('http')) assert(existsSync(join(site, link)), `${link}: no such file`);
}
const [, preview] = html.match(/og:image" content="https:\/\/hardbyte\.github\.io\/hitari\/([^"]+)"/);
assert(existsSync(join(site, preview)), 'the preview image is missing');

const TYPES = { '.html': 'text/html', '.css': 'text/css', '.js': 'text/javascript', '.svg': 'image/svg+xml' };
const server = createServer((request, response) => {
  const file = join(site, request.url === '/' ? 'index.html' : request.url);
  if (!existsSync(file)) return response.writeHead(404).end();
  response.writeHead(200, { 'content-type': TYPES[extname(file)] ?? 'application/octet-stream' }).end(readFileSync(file));
});
await new Promise(ready => server.listen(0, '127.0.0.1', ready));
const address = `http://127.0.0.1:${server.address().port}/`;
const browser = await chromium.launch(process.env.CHROME ? { executablePath: process.env.CHROME } : { channel: 'chrome' });

async function visit(name, options, use, pause = false) {
  const page = await browser.newPage(options), problems = [];
  page.on('pageerror', error => problems.push(error.message));
  page.on('response', response => response.ok() || problems.push(`${response.status()} ${response.url()}`));
  const says = async (part, words) => {
    const text = page.locator(part);
    try { await text.filter({ hasText: words }).waitFor({ timeout: 20_000 }); } catch { assert.fail(`${name}: ${part} says "${await text.innerText()}" and not ${words}`); }
  };
  if (pause) {
    const start = Date.UTC(2026, 0, 1);
    await page.clock.install({ time: start });
    await page.clock.pauseAt(start + 1000);
  }
  await page.goto(address);
  await page.evaluate(() => document.fonts.ready);
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0, `${name}: the page is wider than the window`);
  await use(page, says);
  assert.deepEqual(problems, [], name);
  await page.close();
  console.log(`${name}: fine`);
}
const tab = (page, part, text) => page.locator(`${part} [role=tab]`, { hasText: text }).click();

async function lessons(page, says) {
  await tab(page, '.mesh', 'ERROR'); await says('.mesh .hint', /keeps 20 of 400/);
  await tab(page, '#levels', 'HĪTARI'); await says('#levels .say', /the pod keeps running/);
  await tab(page, '#install .bar', 'INSTALL'); await says('#install', /TelemetryOverridePolicy/);
  await tab(page, '#install', 'PYTHON'); await says('#library', /pip install hitari/);
  await tab(page, '#spans', 'ONE JOIN'); await says('#spans .code', /stones_with_weights/);
  await tab(page, '#context', 'LINK'); await says('#context .say', /two traces, linked/);
  await says('#sampling .say', /1 of 12 failures|0 of 12 failures/);
  await tab(page, '#sampling', 'AFTER 10 SECONDS'); await says('#sampling .say', /12 of 12 failures/);
  await page.click('#sampling .act'); await says('#sampling .say', /7 of 12 failures/);
  await tab(page, '#buckets', 'SECONDS'); await says('#buckets .say', /trays of its own/);
  await page.click('#cardinality .toggles button:last-child'); await says('#cardinality .say', /24,000/);
  await page.locator('#lines button').last().click(); await says('#logs .say', /^trace/);
  await tab(page, '#shutdown', 'SHUT DOWN'); await says('#shutdown .say', /all 20 arrive/);
}

async function incident(page, says, isStill) {
  await page.selectOption('#module', 'weights');
  await page.selectOption('#customer', '42');
  await says('#term', /quarry::weights=debug .*customer\.id == "42".* --for 20m/s);
  await page.click('#set');
  await says('#term', /in force on 3 of 3 instances/);
  await page.click('#away');
  if (!isStill) await page.evaluate(() => scrollTo({ top: 0, behavior: 'instant' })); // it goes on out of view
  if (isStill) await page.click('#set');
  await says('#incident .say', /found it, in [1-9]\d* extra lines?.*still ended it on time/);
  const extra = await page.locator('#tail .extra').allInnerTexts();
  assert(extra.length > 0 && extra.every(line => /42\s+weights/.test(line)), `more than was asked for: ${extra}`);
}

// Dispatch clicks without waiting for animation frames while the page clock is paused.
async function outages(page) {
  // Skip canvas animation while advancing through several incidents.
  await page.addStyleTag({ content: 'canvas { display: none !important }' });
  const click = id => page.locator(id).dispatchEvent('click');
  const term = () => page.locator('#term').innerText();
  const result = () => page.locator('#incident .say').innerText();
  const extra = () => page.locator('#tail .extra').allInnerTexts();

  await click('#set');
  await click('#away');
  await page.clock.runFor(3000);
  assert.doesNotMatch(await term(), /in force/);
  assert.deepEqual(await extra(), []);
  await page.clock.fastForward(13000);
  assert.match(await result(), /all three stayed at info/);

  await click('#set');
  await page.clock.runFor(1000);
  await click('#away');
  await page.clock.runFor(15000);
  assert.match(await term(), /in force on 1 of 3/);
  assert.doesNotMatch(await term(), /in force on [23] of 3/);
  const rows = await extra();
  assert(rows.length && rows.every(line => line.startsWith('4kx2')), 'only the first pod received the override');
  assert.match(await result(), /only 1 of 3 pods confirmed.*expired on time/);
  await page.clock.runFor(2500);
  assert.deepEqual(await extra(), rows);

  // A matching filter is insufficient if the page slept through the entire override.
  await page.locator('#module').selectOption('weights');
  await page.locator('#customer').selectOption('42');
  await click('#set');
  await page.clock.fastForward(16000);
  assert.deepEqual(await extra(), []);
  assert.match(await result(), /no weight calculation for customer 42/);

  await click('#set');
  await page.clock.runFor(16000);
  const diagnostic = await page.locator('#tail .diagnosis').innerText();
  assert((await extra()).includes(diagnostic));
  const match = diagnostic.match(/scale=3 raw=(\d+) tare=(\d+)/);
  assert(match, 'expected a diagnostic log');
  const [, raw, tare] = match;
  assert((await result()).includes(`scale 3 measured ${raw} g. subtracting the tare of ${tare} g gave ${raw - tare} g.`));
}

async function keyboard(page, says) {
  await page.locator('.mesh [aria-selected=true]').focus();
  await page.keyboard.press('ArrowRight'); await says('.mesh [aria-selected=true]', /DEBUG/);
  assert.equal(await page.evaluate(() => document.activeElement.textContent), 'DEBUG');
  await page.locator('#spans canvas').focus();
  const before = await page.innerText('#spans .say'); await page.keyboard.press('ArrowDown');
  assert.notEqual(await page.innerText('#spans .say'), before, 'the arrow keys choose no span');
  await page.locator('#customer').focus(); await page.keyboard.press('ArrowDown'); await says('#term', /customer\.id == "41"/);
  await page.locator('#set').focus(); await page.keyboard.press('Enter'); await says('#term', /Made quarry/);
}

try {
  const phone = { viewport: { width: 390, height: 800 }, hasTouch: true, isMobile: true };
  await Promise.all([
    visit('desktop', { viewport: { width: 1200, height: 850 } }, async (page, says) => { await lessons(page, says); await incident(page, says); }),
    visit('phone', phone, async (page, says) => { await lessons(page, says); await incident(page, says); }),
    visit('reduced motion', { reducedMotion: 'reduce' }, async (page, says) => { await lessons(page, says); await incident(page, says, true); }),
    visit('keyboard', {}, keyboard),
    visit('outages', {}, outages, true),
  ]);
} finally { await browser.close(); server.close(); }
