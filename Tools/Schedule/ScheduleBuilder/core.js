/* Firmware contract: apps/aardwolf/{configuration,outputs}.rs and
 * crates/services/{config,scheduler}/src. No browser dependencies. */
(function (root) {
  'use strict';
  const RATES = [2000, 4000, 8000, 16000, 32000, 48000, 96000];
  const TARGETS = {
    l4: {name: 'Caracal Evo', channels: [1, 4], formats: ['flac'], leds: 3},
    u5: {name: 'Caracal Raylar', channels: [1, 6], formats: ['flac', 'wav'], leds: 5}
  };
  const COLORS = ['#64748b', '#16816a', '#5676cc', '#b36b24', '#9458b0', '#bd526d', '#347d99', '#747d32', '#915b48', '#5760a4', '#a24a89', '#39855c', '#b34a36', '#74655a', '#4974a0', '#7d6c21'];
  const COMMANDS = {
    'audio.set_enabled': {label: 'Recording · on / off', types: ['bool'], defaults: [true]},
    'led.set': {label: 'LED · set on / off', types: ['led', 'bool'], defaults: [0, true]},
    'led.release': {label: 'LED · return to automatic', types: ['led'], defaults: [0]},
    'beeper.beep': {label: 'Beeper · play a tone', types: ['hz', 'ms'], defaults: [1000, 150]},
    'audio.set_sampling_rate': {label: 'Audio · reapply startup rate', types: ['rate'], defaults: [16000]},
    'audio.set_channel_count': {label: 'Audio · reapply startup channels', types: ['channels'], defaults: [6]},
    'recording.set_format': {label: 'Recording · reapply startup encoding', types: ['format'], defaults: ['flac']}
  };
  const byteLength = text => new TextEncoder().encode(text).length;
  const integer = (v, min, max) => Number.isInteger(v) && v >= min && v <= max;
  const rates = (target, channels) => target === 'l4' ? [16000, 32000] : RATES.filter(rate => rate * channels <= 96000);
  const expression = call => `${call.name}(${call.args.map(value => JSON.stringify(value)).join(',')})`;
  function defaults() {
    return {target: 'u5', channels: 6, rate: 16000, format: 'flac', enabled: true, compression: 50,
      schedule: false, repeat: 'daily', revision: 1, slots: Array(24).fill(1),
      states: [
        {id: 0, name: 'Standby', color: COLORS[0], entry: [{name: 'audio.set_enabled', args: [false]}], exit: []},
        {id: 1, name: 'Record', color: COLORS[1], entry: [{name: 'audio.set_enabled', args: [true]}], exit: []}
      ]};
  }
  function normalizeProfile(model) {
    const target = TARGETS[model.target];
    if (!target.channels.includes(model.channels)) model.channels = target.channels.at(-1);
    if (!rates(model.target, model.channels).includes(model.rate)) model.rate = 16000;
    if (!target.formats.includes(model.format)) model.format = target.formats[0];
    // These RPCs can only reassert the selected startup profile.
    for (const state of model.states) for (const phase of ['entry', 'exit']) for (const call of state[phase]) {
      if (call.name === 'audio.set_sampling_rate') call.args[0] = model.rate;
      if (call.name === 'audio.set_channel_count') call.args[0] = model.channels;
      if (call.name === 'recording.set_format') call.args[0] = model.format;
    }
  }
  function validateCall(call, model) {
    const spec = COMMANDS[call.name];
    if (!spec || call.args.length !== spec.types.length) return 'Unknown RPC or argument count.';
    for (let i = 0; i < spec.types.length; i++) {
      const v = call.args[i];
      const valid = {bool: () => typeof v === 'boolean', led: () => integer(v, 0, TARGETS[model.target].leds - 1),
        hz: () => integer(v, 100, 10000), ms: () => integer(v, 1, 5000),
        rate: () => v === model.rate, channels: () => v === model.channels, format: () => v === model.format}[spec.types[i]]();
      if (!valid) return `${call.name}: invalid ${spec.types[i]} argument.`;
    }
    return null;
  }
  function commandBytes(call) {
    // model.rs::encode_call: name length + name + argc + tagged scalars.
    const sizes = {bool: 2, led: 2, hz: 5, ms: 5, rate: 5, channels: 2, format: 1 + 1 + byteLength('recording.Format') + 4};
    return 2 + byteLength(call.name) + COMMANDS[call.name].types.reduce((n, type) => n + sizes[type], 0);
  }
  function config(model) {
    const result = {schema_version: 1,
      audio: {enabled: model.enabled, sampling_rate_hz: model.rate, channel_count: model.channels},
      recording: {format: model.format}};
    if (model.schedule) {
      result.schedule = {format_version: 1, revision: model.revision, enabled: true, repeat: model.repeat,
        slots_per_period: model.slots.length, states: {}, slots: [...model.slots]};
      for (const state of [...model.states].sort((a, b) => a.id - b.id)) {
        result.schedule.states[state.id] = {entry_rpc: state.entry.map(expression), exit_rpc: state.exit.map(expression)};
      }
    } else result.schedule = {enabled: false};
    return result;
  }
  function inspect(model) {
    const errors = [], target = TARGETS[model.target];
    if (!target || !target.channels.includes(model.channels) || !rates(model.target, model.channels).includes(model.rate) || !target.formats.includes(model.format)) errors.push('Choose a supported audio profile.');
    if (typeof model.enabled !== 'boolean') errors.push('Choose the startup recording state.');
    let commands = 0, schedule = 15;
    if (model.schedule) {
      if (!['hourly', 'daily', 'weekly', 'monthly', 'yearly'].includes(model.repeat)) errors.push('Choose a repeat period.');
      if (!integer(model.revision, 0, 4294967295)) errors.push('Revision must be an integer from 0 to 4,294,967,295.');
      if (!integer(model.slots.length, 1, 256)) errors.push('Use between 1 and 256 slots.');
      const ids = model.states.map(state => state.id);
      if (ids.length < 1 || ids.length > 16 || new Set(ids).size !== ids.length || ids.some(id => !integer(id, 0, 15))) errors.push('Use up to 16 unique states numbered 0–15.');
      if (model.slots.some(id => !ids.includes(id))) errors.push('Every slot must reference an existing state.');
      for (const state of model.states) for (const phase of ['entry', 'exit']) {
        if (state[phase].length > 8) errors.push(`${state.name}: maximum eight commands per chain.`);
        for (const call of state[phase]) {
          const error = validateCall(call, model);
          if (error) errors.push(`${state.name}: ${error}`);
          if (COMMANDS[call.name]) commands += commandBytes(call);
        }
      }
      schedule = 15 + Math.ceil(model.slots.length / 2) + model.states.length * 3 + commands;
      if (commands > 256) errors.push(`RPC chains use ${commands}/256 compiled bytes. Remove commands or states.`);
      if (schedule > 512) errors.push(`Schedule uses ${schedule}/512 compiled bytes.`);
    }
    let json = JSON.stringify(config(model), null, 2) + '\n';
    // Dense slots keep 256-slot documents within the firmware input limit.
    if (byteLength(json) > 4096) json = JSON.stringify(config(model)) + '\n';
    const bytes = byteLength(json);
    if (bytes > 4096) errors.push(`Configuration uses ${bytes}/4096 input bytes.`);
    // Four startup settings occupy 110 bytes in persistence.rs; SCH1 adds six.
    const settingBytes = 1 + (1 + byteLength('audio.enabled') + 2) +
      (1 + byteLength('audio.sampling_rate_hz') + 5) + (1 + byteLength('audio.channel_count') + 2) +
      (1 + byteLength('recording.format') + 1 + 1 + byteLength('recording.Format') + 4);
    const journal = settingBytes + 6 + schedule;
    if (journal > 976) errors.push(`Flash snapshot uses ${journal}/976 bytes.`);
    return {errors: [...new Set(errors)], commands, schedule, journal, bytes, json};
  }
  function duty(model) {
    if (!model.schedule) return model.enabled ? 1 : 0;
    const states = new Map(model.states.map(state => [state.id, state]));
    let enabled = model.enabled, previous = null, count = 0;
    const apply = chain => {for (const call of chain) if (call.name === 'audio.set_enabled') enabled = call.args[0];};
    // Warm one complete cycle, then account for exit/entry effects at wraparound.
    for (let cycle = 0; cycle < 2; cycle++) for (const id of model.slots) {
      if (id !== previous) {
        if (previous !== null) apply(states.get(previous)?.exit || []);
        apply(states.get(id)?.entry || []);
        previous = id;
      }
      if (cycle === 1 && enabled) count++;
    }
    return count / model.slots.length;
  }
  function estimates(model) {
    const ratio = model.compression / 100, raw = model.rate * model.channels * 4;
    const bytesPerSecond = model.format === 'flac' ? raw * ratio : model.rate * 4 * (1 + (model.channels - 1) * ratio);
    const fraction = duty(model);
    let cpu = null;
    if (model.rate === 16000 && model.format === 'flac') {
      if (model.target === 'u5' && model.channels === 6) cpu = {mean: 36.7, max: 39.1};
    }
    if (model.target === 'l4' && model.format === 'flac') {
      if (model.rate === 16000 && model.channels === 1) cpu = {mean: 27.6, max: 29.0};
      if (model.rate === 16000 && model.channels === 4) cpu = {mean: 44.5, max: 46.1};
      if (model.rate === 32000 && model.channels === 1) cpu = {mean: 54.1, max: 55.2};
      if (model.rate === 32000 && model.channels === 4) cpu = {mean: 86.5, max: 87.9};
    }
    return {bytesPerSecond, minute: bytesPerSecond * 60 / 1e6, hour: bytesPerSecond * 3600 / 1e6,
      day: bytesPerSecond * 86400 / 1e9, scheduledDay: bytesPerSecond * 86400 * fraction / 1e9, fraction, cpu};
  }
  root.ScheduleCore = {RATES, TARGETS, COLORS, COMMANDS, defaults, rates, normalizeProfile, expression, validateCall, commandBytes, config, inspect, duty, estimates};
  if (typeof module !== 'undefined') module.exports = root.ScheduleCore;
})(typeof globalThis !== 'undefined' ? globalThis : this);
