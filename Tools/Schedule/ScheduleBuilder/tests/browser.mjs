// Dependency-free browser integration test. Node 22+ and local Chrome/Edge.
// rtk proxy node Tools/Schedule/ScheduleBuilder/tests/browser.mjs [browser.exe]
import {spawn} from 'node:child_process';
import {mkdtemp, readFile, writeFile, readdir, rm} from 'node:fs/promises';
import {resolve, join, dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath, pathToFileURL} from 'node:url';
import assert from 'node:assert/strict';

const page = resolve(dirname(fileURLToPath(import.meta.url)), '../index.html');
const dir = await mkdtemp(join(tmpdir(), 'caracal-builder-'));
const browser = spawn(process.argv[2] || 'C:/Program Files/Google/Chrome/Application/chrome.exe', [
  '--headless=new', '--no-sandbox', '--disable-gpu-sandbox', '--in-process-gpu', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-extensions',
  '--disable-background-networking', '--remote-debugging-port=0', `--user-data-dir=${join(dir, 'profile')}`, 'about:blank'
], {stdio: 'ignore', windowsHide: true});
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
let socket, launchError;
browser.on('error', error => { launchError = error; });
try {
  let port;
  for (let i = 0; i < 100; i++) {
    if (launchError) throw launchError;
    try { port = Number((await readFile(join(dir, 'profile/DevToolsActivePort'), 'utf8')).split('\n')[0]); break; } catch {}
    await sleep(100);
  }
  assert(port, 'Browser debugging port unavailable');
  const pages = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  socket = new WebSocket(pages.find(p => p.type === 'page').webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {socket.addEventListener('open', resolve, {once: true}); socket.addEventListener('error', reject, {once: true});});
  let next = 0;
  const pending = new Map(), errors = [], external = [];
  socket.addEventListener('message', event => {
    const message = JSON.parse(event.data);
    if (message.id) {
      const request = pending.get(message.id); pending.delete(message.id);
      if (request) message.error ? request.reject(new Error(JSON.stringify(message.error))) : request.resolve(message.result);
    }
    if (message.method === 'Runtime.exceptionThrown') errors.push(message.params.exceptionDetails);
    if (message.method === 'Network.requestWillBeSent' && /^https?:/.test(message.params.request.url)) external.push(message.params.request.url);
  });
  const call = (method, params = {}) => new Promise((resolve, reject) => {
    const id = ++next;
    const timer = setTimeout(() => {pending.delete(id); reject(new Error(`Browser command timed out: ${method}`));}, 15000);
    pending.set(id, {resolve: value => {clearTimeout(timer); resolve(value);}, reject: error => {clearTimeout(timer); reject(error);}});
    socket.send(JSON.stringify({id, method, params}));
  });
  const evaluate = async expression => {
    const result = await call('Runtime.evaluate', {expression, returnByValue: true, awaitPromise: true});
    if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails));
    return result.result.value;
  };
  const click = id => evaluate(`document.getElementById(${JSON.stringify(id)}).click();true`);
  const set = (id, value, event = 'change') => evaluate(`(() => {const e=document.getElementById(${JSON.stringify(id)}); e.value=${JSON.stringify(String(value))};e.dispatchEvent(new Event(${JSON.stringify(event)},{bubbles:true}));return true})()`);
  const config = () => evaluate('JSON.parse(document.getElementById("preview").textContent)');
  await call('Runtime.enable'); await call('Network.enable'); await call('Page.enable');
  await call('Emulation.setDeviceMetricsOverride', {width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false});
  await call('Page.navigate', {url: pathToFileURL(page).href});
  let ready = false;
  for (let i = 0; i < 100; i++) {if (await evaluate('document.body?.dataset.ready === "true"')) {ready = true; break;} await sleep(50);}
  assert(ready, 'Page did not initialize');
  assert.equal((await config()).audio.channel_count, 6);
  assert.equal((await config()).schedule.enabled, false);
  assert((await evaluate('document.getElementById("cpu-value").textContent')).includes('36.7%'));
  assert((await evaluate('document.getElementById("buffer-note").textContent')).includes('16 KiB per stream'));

  // Every combination offered by the UI must produce a feasible profile.
  for (const target of ['l4', 'u5']) {
    await evaluate(`document.querySelector('input[name=target][value=${target}]').click();true`);
    const channels = await evaluate('[...document.getElementById("channels").options].map(o=>o.value)');
    for (const channel of channels) {
      await set('channels', channel);
      const rates = await evaluate('[...document.getElementById("rate").options].map(o=>o.value)');
      const formats = await evaluate('[...document.getElementById("format").options].map(o=>o.value)');
      for (const rate of rates) for (const format of formats) {
        await set('rate', rate); await set('format', format);
        const output = await config();
        assert.equal(await evaluate('document.getElementById("download").disabled'), false);
        assert.equal(output.audio.sampling_rate_hz, Number(rate));
        assert.equal(output.audio.channel_count, Number(channel));
        if (target === 'l4') {
          assert([16000, 32000].includes(Number(rate))); assert.equal(format, 'flac');
          const mean = Number(rate) === 16000 ? (channel === '1' ? '27.6%' : '44.5%') : (channel === '1' ? '54.1%' : '86.5%');
          assert((await evaluate('document.getElementById("cpu-value").textContent')).includes(mean));
          assert((await evaluate('document.getElementById("cpu-note").textContent')).includes('2 KiB stream buffers'));
          assert((await evaluate('document.getElementById("buffer-note").textContent')).includes('cannot be changed by config.caracal'));
        }
        else assert(Number(rate) * Number(channel) <= 96000);
      }
    }
  }
  await set('channels', 1); await set('rate', 96000); await set('channels', 6);
  assert.equal((await config()).audio.sampling_rate_hz, 16000);
  await set('format', 'flac');
  await click('schedule-enabled'); await click('preset-day');
  let output = await config();
  assert.equal(output.schedule.repeat, 'daily');
  assert.deepEqual(output.schedule.slots.slice(6, 18), Array(12).fill(1));
  assert.equal(await evaluate('document.getElementById("duty").textContent'), '50.00%');
  assert.equal(output.audio.enabled, false);
  await click('preset-duty');
  output = await config();
  assert.equal(output.schedule.repeat, 'hourly');
  assert.deepEqual(output.schedule.slots, [1, ...Array(11).fill(0)]);
  assert.equal(await evaluate('document.getElementById("duty").textContent'), '8.33%');

  // Keyboard painting and real mouse drag.
  await evaluate('document.querySelector(\'[data-state="0"]\').click();document.querySelector(\'[data-slot="0"]\').focus();true');
  await call('Input.dispatchKeyEvent', {type: 'keyDown', key: ' ', code: 'Space', windowsVirtualKeyCode: 32});
  await call('Input.dispatchKeyEvent', {type: 'keyUp', key: ' ', code: 'Space', windowsVirtualKeyCode: 32});
  assert((await config()).schedule.slots.every(id => id === 0));
  await evaluate('document.querySelector(\'[data-state="1"]\').click();document.getElementById("slots").scrollIntoView({block:"center"});true');
  const coords = await evaluate('[0,1,2].map(i=>{const r=document.querySelector(`[data-slot="${i}"]`).getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2}})');
  await call('Input.dispatchMouseEvent', {type: 'mousePressed', ...coords[0], button: 'left', buttons: 1, clickCount: 1});
  for (const position of coords.slice(1)) await call('Input.dispatchMouseEvent', {type: 'mouseMoved', ...position, button: 'left', buttons: 1});
  await call('Input.dispatchMouseEvent', {type: 'mouseReleased', ...coords[2], button: 'left', buttons: 0, clickCount: 1});
  assert.deepEqual((await config()).schedule.slots.slice(0, 3), [1, 1, 1]);
  await set('range-start', 5); await set('range-end', 7); await click('apply-range');
  assert.deepEqual((await config()).schedule.slots.slice(5, 8), [1, 1, 1]);

  // Custom state dropdowns, bounded beep, LED invalidated by target change.
  await click('add-state'); await set('state-name', '<Field & tone>', 'input');
  await evaluate('document.querySelector("[data-add-chain=entry]").click();true');
  await evaluate('(()=>{const e=document.querySelector("[data-chain=entry] .command-name");e.value="beeper.beep";e.dispatchEvent(new Event("change"));return true})()');
  assert.deepEqual((await config()).schedule.states['2'].entry_rpc, ['beeper.beep(1000,150)']);
  await evaluate('(()=>{const e=document.querySelector("[data-chain=entry] input[type=number]");e.value=99;e.dispatchEvent(new Event("change"));return true})()');
  assert.equal(await evaluate('document.getElementById("download").disabled'), true);
  await evaluate('(()=>{const e=document.querySelector("[data-chain=entry] .command-name");e.value="led.set";e.dispatchEvent(new Event("change"));const led=document.querySelector("[data-chain=entry] .command-args select");led.value=4;led.dispatchEvent(new Event("change"));return true})()');
  await evaluate('document.querySelector("input[name=target][value=l4]").click();true');
  assert.equal(await evaluate('document.getElementById("download").disabled'), true);
  await evaluate('document.querySelector("input[name=target][value=u5]").click();true');
  assert.equal(await evaluate('document.getElementById("download").disabled'), false);
  await click('delete-state');

  // Firmware capacities and malformed numeric fields.
  await set('slot-count', 257, 'input');
  assert.equal(await evaluate('document.getElementById("download").disabled'), true);
  await set('slot-count', 256, 'input');
  assert.equal((await config()).schedule.slots.length, 256);
  assert.equal(await evaluate('document.getElementById("download").disabled'), false);
  for (const repeat of ['hourly', 'daily', 'weekly', 'monthly', 'yearly']) {
    await set('repeat', repeat); assert.equal((await config()).schedule.repeat, repeat);
  }
  await set('revision', '', 'input');
  assert.equal(await evaluate('document.getElementById("download").disabled'), true);
  await set('revision', 4294967295, 'input');
  assert.equal(await evaluate('document.getElementById("download").disabled'), false);
  await set('compression', 0, 'input');
  assert.equal(await evaluate('document.getElementById("download").disabled'), true);
  await set('compression', 50, 'input');
  for (let i = 0; i < 7; i++) await evaluate('document.querySelector("[data-add-chain=entry]").click();(()=>{const e=[...document.querySelectorAll("[data-chain=entry] .command-name")].at(-1);e.value="recording.set_format";e.dispatchEvent(new Event("change"))})();true');
  assert.equal(await evaluate('document.getElementById("download").disabled'), true);
  assert((await evaluate('document.getElementById("validation").textContent')).includes('/256 compiled bytes'));
  for (let i = 0; i < 7; i++) await evaluate('document.querySelector("[data-chain=entry] .command-row:nth-child(2) .icon-button:last-child").click();true');
  await click('preset-day');

  // Inspect desktop and mobile geometry; screenshots remain in the temporary directory.
  await evaluate('document.querySelector(".buffer-bench").open=true;true');
  for (const width of [1440, 760, 390]) {
    await call('Emulation.setDeviceMetricsOverride', {width, height: 1100, deviceScaleFactor: 1, mobile: false});
    assert.equal(await evaluate('document.documentElement.scrollWidth <= innerWidth'), true, `Horizontal overflow at ${width}px`);
    await evaluate('window.scrollTo(0,0);true');
    const shot = await call('Page.captureScreenshot', {format: 'png', captureBeyondViewport: true});
    await writeFile(join(dir, `preview-${width}.png`), Buffer.from(shot.data, 'base64'));
  }
  await call('Browser.setDownloadBehavior', {behavior: 'allow', downloadPath: dir});
  const expected = await config(); await click('download');
  for (let i = 0; i < 50; i++) { if ((await readdir(dir)).includes('config.caracal')) break; await sleep(100); }
  const downloaded = JSON.parse(await readFile(join(dir, 'config.caracal'), 'utf8'));
  assert.deepEqual(downloaded, expected);
  assert(!JSON.stringify(downloaded).includes('color'));
  assert.equal(external.length, 0, 'Unexpected external network requests');
  assert.deepEqual(errors, [], 'Browser exceptions');
  console.log(`PASS: 26 audio profiles; presets; keyboard/drag/range painting; RPC arguments; target constraints; capacity guards; UTC periods; desktop/mobile layout; actual config.caracal download; zero external requests.\nPreviews: ${dir}`);
} finally {
  socket?.close();
  browser.kill();
  // Delete only this test's browser profile; retain screenshots and download for review.
  await sleep(400);
  await rm(join(dir, 'profile'), {recursive: true, force: true, maxRetries: 5, retryDelay: 200}).catch(() => {});
}
