/* Plain scripts intentionally support opening index.html directly from disk. */
(() => {
  'use strict';
  const C = ScheduleCore, model = C.defaults();
  const $ = id => document.getElementById(id);
  let selected = 1, slotError = '', compressionError = '', dragging = false, toastTimer;
  const state = () => model.states.find(item => item.id === selected);
  const number = value => value.toLocaleString('en-GB', {maximumFractionDigits: 2, minimumFractionDigits: 2});
  function node(tag, attrs = {}, text) {
    const element = document.createElement(tag);
    for (const [key, value] of Object.entries(attrs)) {
      if (key === 'class') element.className = value;
      else element.setAttribute(key, value);
    }
    if (text !== undefined) element.textContent = text;
    return element;
  }
  function options(select, items, value) {
    select.replaceChildren(...items.map(([id, label]) => node('option', {value: id}, label)));
    select.value = String(value);
  }
  function toast(message) {
    clearTimeout(toastTimer);
    $('toast').textContent = message;
    toastTimer = setTimeout(() => { $('toast').textContent = ''; }, 4500);
  }
  function profile() {
    const target = C.TARGETS[model.target];
    options($('channels'), target.channels.map(n => [n, n === 1 ? 'Mono · 1 channel' : n === 4 ? 'Quadrophonic · 4 channels' : 'Hexaphonic · 6 channels']), model.channels);
    options($('rate'), C.rates(model.target, model.channels).map(rate => [rate, `${rate / 1000} kHz`]), model.rate);
    options($('format'), target.formats.map(format => [format, format.toUpperCase()]), model.format);
    const companions = model.channels - 1;
    $('profile-note').textContent = `${model.channels === 1 ? `MIC1 ${model.format.toUpperCase()}.` : `MIC1 ${model.format.toUpperCase()} reference + ${companions} CRCL companion channels.`} ${model.target === 'l4' ? 'Evo supports 16 or 32 kHz FLAC, in mono or quadrophonic mode.' : 'Raylar supports mono up to 96 kHz; hexaphonic up to 16 kHz.'}`;
    $('compression').disabled = model.format === 'wav' && model.channels === 1;
    $('compression-label').title = $('compression').disabled ? 'Mono WAV is uncompressed; this assumption has no effect.' : '';
  }
  const periodNames = {hourly: 'Hourly', daily: 'Daily', weekly: 'Weekly', monthly: 'Monthly', yearly: 'Yearly'};
  function slotLabel(index) {
    const fraction = index / model.slots.length;
    if (model.repeat === 'monthly' || model.repeat === 'yearly') return `${number(fraction * 100)}%`;
    const total = Math.round(fraction * ({hourly: 3600, daily: 86400, weekly: 604800}[model.repeat]));
    const day = Math.floor(total / 86400), hour = Math.floor(total / 3600) % 24;
    const minute = Math.floor(total / 60) % 60, second = total % 60;
    const pad = n => String(n).padStart(2, '0');
    const time = `${pad(hour)}:${pad(minute)}${second ? ':' + pad(second) : ''}`;
    return (model.repeat === 'weekly' ? ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'][Math.min(day, 6)] + ' ' : '') + time;
  }
  function slotDescription(index) {
    const item = model.states.find(s => s.id === model.slots[index]);
    const end = index + 1 === model.slots.length ? 'end of period' : slotLabel(index + 1);
    return `Slot ${index + 1}: ${slotLabel(index)} to ${end} UTC · State ${item.id}: ${item.name}`;
  }
  function styleSlot(button, index) {
    const item = model.states.find(s => s.id === model.slots[index]);
    button.style.setProperty('--state-color', item.color);
    const rgb = item.color.slice(1).match(/../g).map(hex => {
      const value = parseInt(hex, 16) / 255;
      return value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4;
    });
    button.style.color = rgb[0] * .2126 + rgb[1] * .7152 + rgb[2] * .0722 > .179 ? '#172d25' : '#fff';
    button.setAttribute('aria-label', slotDescription(index));
    button.title = slotDescription(index);
    button.replaceChildren(node('span', {}, slotLabel(index)), node('b', {}, String(item.id)));
  }
  function period() {
    $('timeline-title').textContent = `${periodNames[model.repeat]} timeline`;
    const count = model.slots.length;
    const duration = {hourly: 3600, daily: 86400, weekly: 604800}[model.repeat];
    if (duration) {
      const seconds = duration / count;
      $('slot-duration').textContent = `${count} slots · ${number(seconds >= 60 ? seconds / 60 : seconds)} ${seconds >= 60 ? 'min' : 'sec'} each`;
    } else $('slot-duration').textContent = `${count} equal portions of the calendar ${model.repeat === 'monthly' ? 'month' : 'year'}`;
    $('period-note').textContent = model.repeat === 'weekly' ? 'Weeks begin Monday at 00:00 UTC. All slots have equal duration.' :
      model.repeat === 'monthly' || model.repeat === 'yearly' ? 'Calendar months and years are split into equal elapsed-time portions. Slot boundaries vary with the calendar; these are not fixed days or months.' :
      `Periods align to ${model.repeat === 'hourly' ? 'the start of each UTC hour' : '00:00 UTC'}. All slots have equal duration.`;
  }
  function grid() {
    period();
    $('slots').replaceChildren(...model.slots.map((_, index) => {
      const button = node('button', {type: 'button', class: 'slot', 'data-slot': index});
      styleSlot(button, index);
      return button;
    }));
    const items = model.slots.map((_, index) => [index, `${index + 1} · ${slotLabel(index)}`]);
    options($('range-start'), items, 0);
    options($('range-end'), items, model.slots.length - 1);
  }
  function palette() {
    $('state-palette').replaceChildren(...model.states.map(item => {
      const button = node('button', {type: 'button', class: 'state-chip', 'aria-pressed': String(item.id === selected), 'data-state': item.id});
      button.style.setProperty('--state-color', item.color);
      button.append(node('span', {class: 'swatch', 'aria-hidden': 'true'}), node('span', {}, `${item.id} · ${item.name || 'Unnamed'}`));
      return button;
    }));
    $('add-state').disabled = model.states.length >= 16;
  }
  function currentArgs(name) {
    if (name === 'audio.set_sampling_rate') return [model.rate];
    if (name === 'audio.set_channel_count') return [model.channels];
    if (name === 'recording.set_format') return [model.format];
    return [...C.COMMANDS[name].defaults];
  }
  const argumentLabels = {bool: 'Value', led: 'LED index', hz: 'Frequency (Hz)', ms: 'Duration (ms)', rate: 'Startup rate', channels: 'Startup channels', format: 'Startup encoding'};
  function argumentInput(type, value, onChange, key) {
    const label = node('label', {}, argumentLabels[type]);
    let input;
    if (type === 'hz' || type === 'ms') {
      input = node('input', {type: 'number', min: type === 'hz' ? 100 : 1, max: type === 'hz' ? 10000 : 5000, step: 1});
      input.value = Number.isFinite(value) ? value : '';
      input.addEventListener('change', () => onChange(Number.isFinite(input.valueAsNumber) ? input.valueAsNumber : null));
    } else {
      input = node('select');
      let choices;
      if (type === 'bool') choices = [[true, 'On / true'], [false, 'Off / false']];
      if (type === 'led') choices = Array.from({length: C.TARGETS[model.target].leds}, (_, i) => [i, `LED ${i}`]);
      if (type === 'rate') choices = [[model.rate, `${model.rate / 1000} kHz`]];
      if (type === 'channels') choices = [[model.channels, `${model.channels} ch`]];
      if (type === 'format') choices = [[model.format, model.format.toUpperCase()]];
      if (!choices.some(([id]) => id === value)) choices.push([value, `${value} · unavailable`]);
      options(input, choices, value);
      input.addEventListener('change', () => onChange(type === 'bool' ? input.value === 'true' : type === 'format' ? input.value : Number(input.value)));
    }
    input.setAttribute('aria-label', `${key} ${argumentLabels[type]}`);
    label.append(input);
    return label;
  }
  function chains() {
    $('chains').replaceChildren();
    const item = state();
    for (const phase of ['entry', 'exit']) {
      const heading = node('div', {class: 'chain-heading'});
      const add = node('button', {type: 'button', class: 'text-button', 'data-add-chain': phase}, '+ Add command');
      add.disabled = item[phase].length >= 8;
      add.setAttribute('aria-label', `Add ${phase} command`);
      add.addEventListener('click', () => {item[phase].push({name: 'audio.set_enabled', args: [phase === 'entry']}); chains(); update();});
      heading.append(node('h4', {}, `${phase === 'entry' ? 'On entry' : 'On exit'} · ${item[phase].length}/8`), add);
      const chain = node('div', {class: 'chain', 'data-chain': phase});
      if (!item[phase].length) chain.append(node('p', {class: 'empty-chain'}, 'No commands. Recording keeps its previous setting.'));
      item[phase].forEach((call, index) => {
        const row = node('div', {class: 'command-row'});
        const select = node('select', {class: 'command-name', 'aria-label': `${phase} command ${index + 1}`});
        options(select, Object.entries(C.COMMANDS).map(([name, spec]) => [name, spec.label]), call.name);
        select.addEventListener('change', () => {call.name = select.value; call.args = currentArgs(call.name); chains(); update();});
        row.append(select);
        const args = node('div', {class: 'command-args'});
        C.COMMANDS[call.name].types.forEach((type, i) => args.append(argumentInput(type, call.args[i], value => {
          call.args[i] = value; chains(); update();
        }, `${phase} command ${index + 1}`)));
        row.append(args);
        const actions = node('div', {class: 'command-actions'});
        for (const [text, title, offset] of [['↑', 'Move up', -1], ['↓', 'Move down', 1], ['×', 'Remove', 0]]) {
          const button = node('button', {type: 'button', class: 'icon-button', title, 'aria-label': `${title} ${phase} command ${index + 1}`}, text);
          button.disabled = offset !== 0 && (index + offset < 0 || index + offset >= item[phase].length);
          button.addEventListener('click', () => {
            if (offset) [item[phase][index], item[phase][index + offset]] = [item[phase][index + offset], item[phase][index]];
            else item[phase].splice(index, 1);
            chains(); update();
          });
          actions.append(button);
        }
        row.append(actions, node('code', {class: 'rpc-expression'}, C.expression(call)));
        chain.append(row);
      });
      $('chains').append(heading, chain);
    }
  }
  function editor() {
    const item = state();
    $('state-number').textContent = item.id;
    $('state-name').value = item.name;
    $('state-color').value = item.color;
    const inUse = model.slots.includes(item.id);
    $('delete-state').disabled = inUse || model.states.length === 1;
    $('delete-state').title = inUse ? 'Paint this state’s slots with another state before deleting it.' : 'Delete this unused state';
    chains();
  }
  function showSchedule() {
    $('schedule-content').hidden = !model.schedule;
    $('schedule-off').hidden = model.schedule;
  }
  function issues() {
    const result = C.inspect(model);
    if (model.schedule && slotError) result.errors.push(slotError);
    if (compressionError) result.errors.push(compressionError);
    return result;
  }
  function update() {
    const result = issues(), estimate = C.estimates(model);
    $('preview').textContent = result.json;
    $('file-size').textContent = `${result.bytes.toLocaleString('en-GB')} B`;
    $('download').disabled = $('copy').disabled = result.errors.length > 0;
    $('validation').classList.toggle('invalid', result.errors.length > 0);
    if (result.errors.length) {
      const list = node('ul');
      list.append(...result.errors.map(error => node('li', {}, error)));
      $('validation').replaceChildren(list);
    } else $('validation').textContent = `✓ Valid for ${C.TARGETS[model.target].name}${model.schedule ? ' · schedule enabled' : ' · schedule disabled'}`;
    $('mb-minute').textContent = number(estimate.minute);
    $('mb-hour').textContent = number(estimate.hour);
    $('gb-day').textContent = number(estimate.day);
    $('duty').textContent = `${number(estimate.fraction * 100)}%`;
    $('duty-label').textContent = model.schedule ? 'Scheduled recording duty' : 'Startup recording duty';
    $('scheduled-day').textContent = `${number(estimate.scheduledDay)} GB`;
    $('cpu-meter').hidden = !estimate.cpu;
    if (estimate.cpu) {
      $('cpu-value').replaceChildren(document.createTextNode(`${estimate.cpu.mean}% `), node('small', {}, `mean · ${estimate.cpu.max}% window max`));
      $('cpu-fill').style.width = `${estimate.cpu.mean}%`;
      $('cpu-meter').setAttribute('aria-valuenow', estimate.cpu.mean);
      $('cpu-meter').setAttribute('aria-valuetext', `${estimate.cpu.mean}% mean; ${estimate.cpu.max}% peak`);
      $('cpu-note').textContent = model.target === 'l4'
        ? 'Earlier L4 bench with 2 KiB stream buffers: one minute, 4 December 2026. Mean and peak use approximately one-second recording windows. GPS and the SD presence switch were bypassed; zero lost/substituted frames and SD readback passed. The current GPS/scheduler reference has not been recording-qualified.'
        : 'Hardware-only U5 firmware: 605 seconds at 6 ch / 16 kHz / FLAC + CRCL, 3 December 2026. Full application load, measured in 10-second executor windows while recording.';
    } else {
      $('cpu-value').replaceChildren(document.createTextNode('Not measured'));
      $('cpu-fill').style.width = '0';
      $('cpu-meter').removeAttribute('aria-valuenow');
      $('cpu-meter').setAttribute('aria-valuetext', 'Not measured');
      $('cpu-note').textContent = 'No comparable CPU measurement is available for this hardware-only profile. Supported settings do not imply field qualification.';
    }
    $('buffer-note').textContent = model.target === 'u5'
      ? 'U5 already buffers 16 KiB per stream across three streams (48 KiB total). Its 512-byte sector size is not the stream buffer size. It already batches writes; the L4 buffer improvement does not directly apply. Further increases would need separate profiling, and occasional SD card stalls can still occur.'
      : 'L4 now uses 2 KiB per stream and supports 16 or 32 kHz mono and quad FLAC in the 4 December reference. Earlier short benches show limited CPU margin at 32 kHz quad; field reliability is unqualified. Stream buffer size is selected in firmware and cannot be changed by config.caracal.';
    $('command-budget').textContent = `${result.commands}/256 RPC bytes · ${result.schedule}/512 schedule bytes · ${result.bytes}/4096 file bytes`;
  }
  function paint(index) {
    if (model.slots[index] === selected) return;
    model.slots[index] = selected;
    styleSlot($('slots').children[index], index);
    $('delete-state').disabled = true;
    $('delete-state').title = 'Paint this state’s slots with another state before deleting it.';
    update();
  }
  function resizeSlots(count) {
    const previous = [...model.slots];
    model.slots = Array.from({length: count}, (_, i) => previous[Math.min(previous.length - 1, Math.floor(i * previous.length / count))]);
    grid(); editor(); update();
  }
  document.querySelectorAll('input[name=target]').forEach(input => input.addEventListener('change', () => {
    model.target = input.value;
    C.normalizeProfile(model);
    profile(); chains(); update();
    toast(`Using ${C.TARGETS[model.target].name} supported settings.`);
  }));
  for (const id of ['channels', 'rate', 'format']) $(id).addEventListener('change', () => {
    const previousRate = model.rate;
    model[id] = id === 'format' ? $(id).value : Number($(id).value);
    C.normalizeProfile(model); profile(); chains(); update();
    if (id === 'channels' && previousRate !== model.rate) toast('Sampling rate adjusted to 16 kHz for multichannel capture.');
  });
  $('enabled').addEventListener('change', () => { model.enabled = $('enabled').checked; update(); });
  $('schedule-enabled').addEventListener('change', () => { model.schedule = $('schedule-enabled').checked; showSchedule(); update(); });
  $('repeat').addEventListener('change', () => { model.repeat = $('repeat').value; grid(); update(); });
  $('slot-count').addEventListener('input', () => {
    const count = $('slot-count').valueAsNumber;
    slotError = Number.isInteger(count) && count >= 1 && count <= 256 ? '' : 'Slots per period must be an integer from 1 to 256.';
    if (!slotError) resizeSlots(count); else update();
  });
  $('revision').addEventListener('input', () => { model.revision = $('revision').valueAsNumber; update(); });
  $('compression').addEventListener('input', () => {
    const value = $('compression').valueAsNumber;
    compressionError = Number.isInteger(value) && value >= 1 && value <= 150 ? '' : 'Compression assumption must be an integer from 1 to 150%.';
    if (!compressionError) model.compression = value;
    update();
  });
  $('state-palette').addEventListener('click', event => {
    const button = event.target.closest('[data-state]');
    if (!button) return;
    selected = Number(button.dataset.state); palette(); editor();
  });
  $('add-state').addEventListener('click', () => {
    if (model.states.length >= 16) return;
    selected = Array.from({length: 16}, (_, i) => i).find(id => !model.states.some(item => item.id === id));
    model.states.push({id: selected, name: `State ${selected}`, color: C.COLORS[selected], entry: [], exit: []});
    palette(); editor(); update(); $('state-name').focus(); $('state-name').select();
  });
  $('delete-state').addEventListener('click', () => {
    if (model.slots.includes(selected) || model.states.length <= 1) return;
    model.states = model.states.filter(item => item.id !== selected); selected = model.states[0].id;
    palette(); editor(); update();
  });
  $('state-name').addEventListener('input', () => {
    state().name = $('state-name').value;
    palette();
    [...$('slots').children].forEach((button, index) => styleSlot(button, index));
    update();
  });
  $('state-color').addEventListener('input', () => {
    state().color = $('state-color').value;
    palette();
    [...$('slots').children].forEach((button, index) => styleSlot(button, index));
  });
  $('slots').addEventListener('pointerdown', event => {
    const button = event.target.closest('[data-slot]');
    if (!button || event.button !== 0) return;
    dragging = event.pointerType !== 'touch';
    paint(Number(button.dataset.slot));
  });
  $('slots').addEventListener('pointerover', event => {
    const button = event.target.closest('[data-slot]');
    if (dragging && event.buttons === 1 && button) paint(Number(button.dataset.slot));
  });
  document.addEventListener('pointerup', () => { dragging = false; });
  document.addEventListener('pointercancel', () => { dragging = false; });
  $('slots').addEventListener('click', event => {
    const button = event.target.closest('[data-slot]');
    if (button) paint(Number(button.dataset.slot));
  });
  $('apply-range').addEventListener('click', () => {
    const start = Number($('range-start').value), end = Number($('range-end').value);
    if (end < start) { toast('Choose an end slot at or after the start slot.'); return; }
    for (let i = start; i <= end; i++) model.slots[i] = selected;
    grid(); editor(); update();
  });
  $('fill-slots').addEventListener('click', () => {model.slots.fill(selected); grid(); editor(); update();});
  function preset(kind) {
    // Preserve user states; reuse only exact recording/standby definitions.
    const get = enabled => model.states.find(item => item.entry.length === 1 && item.exit.length === 0 &&
      item.entry[0].name === 'audio.set_enabled' && item.entry[0].args[0] === enabled);
    let on = get(true), off = get(false);
    const needed = Number(!on) + Number(!off);
    if (model.states.length + needed > 16) { toast('This preset needs recording and standby states. Remove an unused state first.'); return; }
    for (const enabled of [false, true]) if (!get(enabled)) {
      const id = Array.from({length: 16}, (_, i) => i).find(n => !model.states.some(item => item.id === n));
      model.states.push({id, name: enabled ? 'Record' : 'Standby', color: enabled ? '#16816a' : '#64748b', entry: [{name: 'audio.set_enabled', args: [enabled]}], exit: []});
    }
    on = get(true); off = get(false);
    model.repeat = kind === 'day' ? 'daily' : 'hourly';
    model.slots = Array.from({length: kind === 'day' ? 24 : 12}, (_, i) => (kind === 'day' ? i >= 6 && i < 18 : i === 0) ? on.id : off.id);
    model.enabled = false; selected = on.id; slotError = '';
    $('enabled').checked = false; $('repeat').value = model.repeat; $('slot-count').value = model.slots.length;
    palette(); grid(); editor(); update();
    toast(kind === 'day' ? 'Recording scheduled for 06:00–18:00 UTC each day.' : 'Recording scheduled for the first 5 minutes of each UTC hour.');
  }
  $('preset-day').addEventListener('click', () => preset('day'));
  $('preset-duty').addEventListener('click', () => preset('duty'));
  $('download').addEventListener('click', () => {
    const result = issues();
    if (result.errors.length) return;
    const url = URL.createObjectURL(new Blob([result.json], {type: 'application/json;charset=utf-8'}));
    const link = node('a', {href: url, download: 'config.caracal'});
    document.body.append(link); link.click(); link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    toast('Configuration downloaded. Copy config.caracal to the SD card root.');
  });
  $('copy').addEventListener('click', async () => {
    const result = issues();
    if (result.errors.length) return;
    try {
      if (!navigator.clipboard?.writeText) throw new Error('Clipboard unavailable');
      await navigator.clipboard.writeText(result.json);
      toast('Configuration copied.');
    } catch {
      // file:// clipboard permissions differ between browsers.
      $('preview').parentElement.open = true;
      const selection = window.getSelection(), range = document.createRange();
      range.selectNodeContents($('preview')); selection.removeAllRanges(); selection.addRange(range);
      toast('Configuration selected in the preview. Press Ctrl+C (or ⌘C) to copy.');
    }
  });
  profile(); palette(); grid(); editor(); showSchedule(); update();
  document.body.dataset.ready = 'true';
})();
