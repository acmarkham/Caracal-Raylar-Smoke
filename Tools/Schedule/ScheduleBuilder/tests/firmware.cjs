// Offline end-to-end contract check against the actual Rust firmware libraries.
const {mkdtempSync, writeFileSync, copyFileSync, rmSync} = require('node:fs');
const {join, resolve} = require('node:path');
const {tmpdir} = require('node:os');
const {spawnSync} = require('node:child_process');
const assert = require('node:assert/strict');
const C = require('../core.js');
const directory = mkdtempSync(join(tmpdir(), 'caracal-config-fixtures-'));
let sequence = 0;
function save(model) {
  const result = C.inspect(model);
  assert.deepEqual(result.errors, []);
  writeFileSync(join(directory, `${model.target}-${sequence++}.caracal`), result.json);
}
try {
  for (const target of ['l4', 'u5']) for (const channels of C.TARGETS[target].channels) for (const rate of C.rates(target, channels)) for (const format of C.TARGETS[target].formats) {
    const m = {...C.defaults(), target, channels, rate, format};
    save(m);
    m.schedule = true;
    m.slots = Array.from({length: 256}, (_, i) => i % 2);
    m.states[0].entry.push({name: 'led.set', args: [2, false]});
    m.states[1].entry.push({name: 'led.set', args: [2, true]});
    m.states[1].exit.push({name: 'beeper.beep', args: [1000, 150]});
    save(m);
  }
  // Exercise every registered scalar type, enum, repeat and maximum revision.
  for (const repeat of ['hourly', 'daily', 'weekly', 'monthly', 'yearly']) {
    const m = C.defaults();
    Object.assign(m, {schedule: true, repeat, revision: 4294967295});
    m.states[0].entry = Object.keys(C.COMMANDS).map(name => ({name, args: [...C.COMMANDS[name].defaults]}));
    C.normalizeProfile(m); save(m);
  }
  const root = resolve(__dirname, '../../../..');
  // Preserve the repository's pinned/yanked dependencies in this isolated check.
  copyFileSync(join(root, 'Cargo.lock'), join(__dirname, 'firmware-check/Cargo.lock'));
  const result = spawnSync('rtk', ['proxy', 'cargo', 'run', '--manifest-path', join(__dirname, 'firmware-check/Cargo.toml'),
    '--target', 'x86_64-pc-windows-msvc', '--target-dir', join(root, 'target/schedule-builder-check'), '--offline', '--', directory],
    {cwd: root, stdio: 'inherit', windowsHide: true});
  if (result.error) throw result.error;
  process.exitCode = result.status ?? 1;
} finally {
  // The resolved directory is created by mkdtemp in the system temporary root.
  rmSync(directory, {recursive: true, force: true});
}
