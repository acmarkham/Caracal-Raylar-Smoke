const {test} = require('node:test');
const assert = require('node:assert/strict');
const {readFileSync} = require('node:fs');
const {resolve} = require('node:path');
const C = require('../core.js');
const root = resolve(__dirname, '../../../..');

test('all exported audio profiles match the firmware admission matrix', () => {
  let allowed = 0;
  for (const target of ['l4', 'u5']) for (const channels of [1, 4, 6]) for (const rate of C.RATES) for (const format of ['flac', 'wav']) {
    const m = {...C.defaults(), target, channels, rate, format};
    const expected = target === 'l4' ? channels <= 4 && [16000, 32000].includes(rate) && format === 'flac' : channels !== 4 && rate * channels <= 96000;
    assert.equal(C.inspect(m).errors.length === 0, expected, `${target}/${channels}/${rate}/${format}`);
    if (expected) {
      allowed++;
      assert(C.TARGETS[target].channels.includes(channels));
      assert(C.rates(target, channels).includes(rate));
      assert(C.TARGETS[target].formats.includes(format));
    }
  }
  assert.equal(allowed, 26);
});

test('target/profile changes keep every startup reassertion feasible', () => {
  const m = C.defaults();
  m.states[0].entry = [
    {name: 'audio.set_sampling_rate', args: [96000]},
    {name: 'audio.set_channel_count', args: [6]},
    {name: 'recording.set_format', args: ['wav']}
  ];
  Object.assign(m, {target: 'l4', rate: 96000, channels: 6, format: 'wav'});
  C.normalizeProfile(m);
  assert.deepEqual([m.rate, m.channels, m.format], [16000, 4, 'flac']);
  assert.deepEqual(m.states[0].entry.map(c => c.args[0]), [16000, 4, 'flac']);
});

test('L4 preserves 32 kHz when switching between mono and quad', () => {
  const m = {...C.defaults(), target: 'l4', rate: 32000, channels: 1};
  m.schedule = true;
  m.states[0].entry = [
    {name: 'audio.set_sampling_rate', args: [16000]},
    {name: 'audio.set_channel_count', args: [6]}
  ];
  for (const channels of [1, 4, 1]) {
    m.channels = channels;
    C.normalizeProfile(m);
    assert.equal(m.rate, 32000);
    assert.deepEqual(m.states[0].entry.map(c => c.args[0]), [32000, channels]);
    assert.deepEqual(C.inspect(m).errors, []);
    assert.equal(C.config(m).audio.sampling_rate_hz, 32000);
  }
});

test('RPC validation catches output hardware and beep bounds', () => {
  const m = C.defaults();
  for (const [name, args] of [['led.set', [5, true]], ['beeper.beep', [99, 100]], ['beeper.beep', [1000, 5001]], ['audio.set_sampling_rate', [48000]]]) assert(C.validateCall({name, args}, m));
  assert.equal(C.validateCall({name: 'beeper.beep', args: [10000, 5000]}, m), null);
  m.target = 'l4';
  assert(C.validateCall({name: 'led.release', args: [3]}, m));
  assert.equal(C.validateCall({name: 'led.release', args: [2]}, m), null);
});

test('compiled schedule sizes agree with the firmware binary fixture', () => {
  const m = C.defaults(); m.schedule = true;
  m.slots = Array.from({length: 256}, (_, i) => i % 3);
  m.states = [0, 1, 2].map(id => ({id, name: `LED ${id}`,
    entry: [{name: 'led.set', args: [id, true]}, {name: 'beeper.beep', args: [[700, 1000, 1400][id], 150]}],
    exit: [{name: 'led.set', args: [id, false]}]}));
  const binary = readFileSync(resolve(root, 'apps/aardwolf/fixtures/output-schedule-v1.bin'));
  assert.equal(C.inspect(m).schedule, binary.length);
  assert.equal(binary.length, 299);
  assert.deepEqual(C.inspect(m).errors, []);
  // A real file from the repository must keep its canonical schedule shape.
  const fixture = JSON.parse(readFileSync(resolve(root, 'docs/scheduler/l4-minute/config.caracal'), 'utf8'));
  Object.assign(m, {target: 'l4', rate: 16000, channels: 1, format: 'flac', revision: fixture.schedule.revision, repeat: 'hourly', slots: fixture.schedule.slots});
  m.states = [0, 1].map(id => ({id, name: `State ${id}`, entry: [
    {name: 'audio.set_enabled', args: [!!id]}, {name: 'led.set', args: [2, !!id]}], exit: []}));
  assert.deepEqual(C.config(m).schedule, {...fixture.schedule, states: Object.fromEntries(Object.entries(fixture.schedule.states).map(([id, value]) => [id, {...value, exit_rpc: []}]))});
});

test('capacity, missing states and invalid revisions block export', () => {
  const m = C.defaults(); m.schedule = true;
  m.states[0].entry = Array.from({length: 8}, () => ({name: 'beeper.beep', args: [1000, 150]}));
  m.states[1].entry = Array.from({length: 8}, () => ({name: 'beeper.beep', args: [1000, 150]}));
  assert(C.inspect(m).errors.some(e => e.includes('/256 compiled bytes')));
  m.states[0].entry.push({name: 'audio.set_enabled', args: [true]});
  assert(C.inspect(m).errors.some(e => e.includes('eight commands')));
  m.slots[0] = 15; m.revision = 2 ** 32;
  assert(C.inspect(m).errors.some(e => e.includes('existing state')));
  assert(C.inspect(m).errors.some(e => e.includes('Revision')));
});

test('duty accounting respects entry, exit, adjacent slots and cycle wrap', () => {
  const m = C.defaults(); m.schedule = true;
  m.slots = [0, 1, 1, 0];
  assert.equal(C.duty(m), .5);
  m.states[1].entry = []; m.states[0].exit = [{name: 'audio.set_enabled', args: [true]}];
  assert.equal(C.duty(m), .5);
  m.states[0].entry = []; // Exit of 0 enables audio; nothing turns it off.
  assert.equal(C.duty(m), 1);
  m.enabled = false; m.slots = [1, 1, 1, 1];
  assert.equal(C.duty(m), 0); // No transition to state 0; audio stays off.
  m.states[1].entry = [{name: 'audio.set_enabled', args: [true]}];
  m.states[1].exit = [{name: 'audio.set_enabled', args: [false]}];
  assert.equal(C.duty(m), 1); // No exit/entry on adjacent identical states.
});

test('storage uses decimal units, WAV MIC1 and compressed companions', () => {
  const m = {...C.defaults(), channels: 1, rate: 16000, format: 'wav'};
  assert.equal(C.estimates(m).minute, 3.84);
  assert.equal(C.estimates(m).day, 5.5296);
  m.channels = 6;
  assert.equal(C.estimates(m).minute, 13.44);
  m.format = 'flac';
  assert.equal(C.estimates(m).minute, 11.52);
  assert.deepEqual(C.estimates(m).cpu, {mean: 36.7, max: 39.1});
  m.target = 'l4'; assert.equal(C.estimates(m).cpu, null);
  m.channels = 1;
  assert.deepEqual(C.estimates(m).cpu, {mean: 27.6, max: 29.0});
  m.channels = 4;
  assert.deepEqual(C.estimates(m).cpu, {mean: 44.5, max: 46.1});
  m.rate = 32000;
  assert.deepEqual(C.estimates(m).cpu, {mean: 86.5, max: 87.9});
  m.channels = 1;
  assert.deepEqual(C.estimates(m).cpu, {mean: 54.1, max: 55.2});
});
