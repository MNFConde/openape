// Only use the loopback address printed by our own demo daemon.
import { chromium } from 'playwright';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createInterface } from 'node:readline';
import { existsSync, mkdirSync, mkdtempSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join, resolve } from 'node:path';
import assert from 'node:assert/strict';

const root = fileURLToPath(new URL('../../', import.meta.url));
const bundle = resolve(root, process.env.OPENAPE_WEB_PACKAGE ?? 'tmp/openape');
mkdirSync(join(root, 'tmp'), {recursive: true});
const state = mkdtempSync(join(root, 'tmp/web-check-'));
const auditPath = join(state, 'write-audit.jsonl');
const audit = () => existsSync(auditPath)
  ? readFileSync(auditPath, 'utf8').trim().split('\n').filter(Boolean).map(x => JSON.parse(x)) : [];
const child = spawn(join(bundle, 'openaped'), [
  '--demo', '--state-dir', state, '--static-dir', join(bundle, 'ui'), '--listen', '127.0.0.1:0'
], {stdio: ['ignore', 'pipe', 'inherit']});
const exit = once(child, 'exit');
const timer = setTimeout(() => child.kill(), 60000);
let browser, page;
try {
  let url;
  const lines = createInterface({input: child.stdout});
  for await (const line of lines) {
    const match = /^openaped 监听 (http:\/\/127\.0\.0\.1:\d+)$/.exec(line);
    if (match) { url = match[1]; break; }
  }
  assert.ok(url, 'demo daemon did not announce its endpoint');
  browser = await chromium.launch({executablePath: process.env.CHROME_BIN, headless: true});
  page = await browser.newPage();
  page.setDefaultTimeout(12000);
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  await page.goto(url, {waitUntil: 'domcontentloaded'});
  const wait = (id, text) => page.locator(id).filter({hasText: text}).waitFor();
  await wait('#status', /已收 \d+ 帧/);
  await page.locator('#chart canvas').first().waitFor();
  const row = page.locator('#variables tr').filter({has: page.getByRole('cell', {name: 'cal_kp', exact: true})});
  await row.locator('input').fill('1.6');
  const write = row.getByRole('button', {name: '写'});
  await write.click();
  await wait('#write-result', '当前没有写权凭据');
  assert.equal(audit().length, 0);
  await page.click('#lease-acquire');
  await wait('#lease-note', '已取得 human 写权');
  for (const accept of [false, true]) {
    assert.equal(child.exitCode, null);
    const dialog = page.waitForEvent('dialog');
    const click = write.click();
    const prompt = await dialog;
    assert.match(prompt.message(), /写入 cal_kp @ /);
    if (accept) await prompt.accept(); else await prompt.dismiss();
    await click;
    if (!accept) assert.equal(audit().length, 0);
  }
  await wait('#write-result', '写后');
  const entries = audit();
  assert.equal(entries.length, 1);
  assert.equal(entries[0].symbol, 'cal_kp');
  assert.equal(entries[0].after, 'cdcccc3f');
  await page.click('#lease-release');
  await wait('#lease-note', '已释放写权');
  await wait('#lease-holder', '无人持有');
  assert.deepEqual(errors, []);
  console.log('PASS  gRPC-Web stream, chart, lease, cancellation, verified write and release');
} catch (e) {
  if (page) {
    console.error((await page.locator('body').innerText()).slice(0, 700));
    await page.screenshot({path: join(state, 'failure.png')});
  }
  throw e;
} finally {
  clearTimeout(timer);
  child.kill();
  await browser?.close();
  await exit;
}
