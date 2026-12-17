#!/usr/bin/env python3
"""Decoded RFTEST RTT logs -> offline HTML + JSON + CSV, using only Python's stdlib."""
from __future__ import annotations

import argparse
import collections
import csv
import json
import math
from pathlib import Path
import re
import statistics

MODES = {1: "Quiet", 2: "CPU busy", 3: "Audio + codecs", 4: "Dummy SD writes", 5: "Recording",
         6: "Clock + microphones", 7: "Capture without codecs"}
ANSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
LINE = re.compile(r"\bRFTEST\s+(\w+)\s+(.*)")
FIELD = re.compile(r"\b([a-zA-Z_][\w]*)=([^\s]+)")
ERRORS = ("uart_errors", "frame_errors", "audio_errors", "queue_errors")
METRICS = ("noise", "agc", "cw", "jam_state", "ofs_i", "ofs_q", "mag_i", "mag_q", "pga", "sv", "fix_ok", "cno")


def read_text(path: Path) -> str:
    data = path.read_bytes()
    return data.decode("utf-16" if data.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8-sig", errors="replace")


def parse(text: str, label: str) -> list[dict]:
    """Keep boot sessions separate; a capture can contain resets or start mid-run."""
    sessions: list[dict] = []
    current = None
    for line_number, line in enumerate(text.splitlines(), 1):
        match = LINE.search(ANSI.sub("", line))
        if not match:
            if current and re.search(r"panicked|HardFault|probe.*disconnected", line, re.I):
                current["warnings"].append(f"line {line_number}: {line.strip()[:200]}")
            continue
        kind, body = match.groups()
        if current is None or kind == "boot":
            current = {"label": f"{label} / boot {len(sessions) + 1}", "events": [], "warnings": []}
            sessions.append(current)
            if kind != "boot":
                current["warnings"].append("Capture starts after boot; receiver identity/profile may be missing.")
        record = {"kind": kind, "line": line_number}
        for key, value in FIELD.findall(body):
            # Hex payloads and free-form strings must not become giant decimal integers.
            if key != "hex" and re.fullmatch(r"-?\d+", value):
                record[key] = int(value)
            elif value in ("true", "false"):
                record[key] = value == "true"
            else:
                record[key] = value
        if kind in ("version", "extension"):
            record["text"] = body
        required = {
            "state": ("ms", "cycle", "mode", "duration_ms"),
            "end": ("ms", "cycle", "mode", "elapsed_ms"),
            "rf": ("ms", "cycle", "mode", "block", "noise"),
            "hw": ("ms", "cycle", "mode", "block", "noise"),
            "hw2": ("ms", "cycle", "mode", "block", "ofs_i", "ofs_q"),
            "nav": ("ms", "cycle", "mode", "tow_ms", "fix", "flags", "sv"),
            "span": ("ms", "cycle", "mode", "seq", "block", "pga", "center_hz", "span_hz", "res_hz"),
            "bins": ("ms", "cycle", "mode", "seq", "block", "offset"),
            "sat": ("ms", "cycle", "mode", "seq", "tow_ms", "gnss", "sv", "cno"),
            "trial": ("ms", "cycle", "round", "case", "pdm_hz", "divider", "fosr", "shift"),
        }.get(kind, ())
        if any(type(record.get(key)) is not int for key in required):
            current["warnings"].append(f"Truncated/invalid {kind} record at line {line_number}; omitted.")
            continue
        current["events"].append(record)
    return sessions


def median(values):
    values = list(values)
    return statistics.median(values) if values else None


def analyse(session: dict, settle: float = 3, tail: float = 1) -> dict:
    events = session["events"]
    warnings = list(session["warnings"])
    boot = next((e for e in events if e["kind"] == "boot"), {})
    if boot and boot.get("schema") != 1:
        raise ValueError(f"Unsupported RFTEST schema: {boot.get('schema')}")
    receiver = next((e for e in events if e["kind"] == "receiver"), {})
    sweep = any(e["kind"] == "experiment" and e.get("name") in ("audio_clock_sweep", "audio_low_frequency_sweep") for e in events)
    trials = {e["cycle"]: e for e in events if e["kind"] == "trial"}

    def context(e):
        trial = trials.get(e.get("cycle"), {})
        known = bool(trial) or not sweep
        actual = (trial["clock_num"] / trial["clock_den"] if trial.get("clock_den", 0) > 0
                  else trial.get("pdm_hz", 3_200_000 if known else None))
        requested = (trial["requested_num"] / trial["requested_den"] if trial.get("requested_den", 0) > 0
                     else trial.get("requested_hz", actual))
        rate = (trial["rate_num"] / trial["rate_den"] if trial.get("rate_den", 0) > 0
                else trial.get("rate", boot.get("rate", 16000)))
        divider = trial.get("divider", 25 if known else None)
        return {"case": trial.get("case", 0 if known else -1),
                "case_name": trial.get("name", "legacy_3m2_very_high" if known else "unknown_profile"),
                "pdm_hz": actual, "requested_hz": requested,
                "clock_error_ppm": (actual / requested - 1) * 1e6 if actual and requested else None,
                "rate_hz": rate if known else None, "codec_rate": trial.get("codec_rate", boot.get("rate", 16000)),
                "mic_mode": trial.get("mic_mode", "unreported"), "duty_ok": trial.get("duty_ok"),
                "duty_min_percent": 100 * (divider // 2) / divider if divider else None,
                "duty_max_percent": 100 * (1 - (divider // 2) / divider) if divider else None,
                "slew": trial.get("slew", "very_high" if known else "unknown"),
                "divider": divider, "iosr": trial.get("iosr", 1 if known else None),
                "fosr": trial.get("fosr", 3_200_000 // boot.get("rate", 16000) if known else None),
                "shift": trial.get("shift"), "round": trial.get("round", e.get("cycle", 0))}
    if not any(e["kind"] == "profile" and e.get("verified") is True for e in events):
        warnings.append("No verified continuous receiver profile in capture.")
    starts, ends = {}, {}
    for e in events:
        key = (e.get("cycle"), e.get("mode"))
        if e["kind"] == "state":
            if key in starts:
                warnings.append(f"Duplicate state start {key}.")
            starts[key] = e
        elif e["kind"] == "end":
            ends[key] = e
    states = []
    for key, start in starts.items():
        end = ends.get(key)
        state = {**context(start), "cycle": key[0], "mode": key[1], "start": start.get("ms", 0),
                 "end": end.get("ms") if end else None, "complete": end is not None}
        states.append(state)
        if end is None:
            warnings.append(f"Cycle {key[0]}, mode {key[1]} is incomplete; omitted from summaries.")
        else:
            if key[1] in (1, 2, 3, 6, 7) and end.get("sd_blocks", 0):
                warnings.append(f"Unexpected SD writes in cycle {key[0]}, mode {key[1]}.")
            if key[1] in (1, 2, 3, 6, 7) and end.get("sd_read_blocks", 0):
                warnings.append(f"Unexpected SD reads in cycle {key[0]}, mode {key[1]}.")
            if key[1] in (1, 2, 4, 6) and end.get("audio_frames", 0):
                warnings.append(f"Unexpected audio in cycle {key[0]}, mode {key[1]}.")
            if key[1] in (4, 5) and not end.get("sd_blocks", 0):
                warnings.append(f"No SD writes in cycle {key[0]}, mode {key[1]}.")
            if key[1] in (3, 5, 7) and not end.get("audio_frames", 0):
                warnings.append(f"No audio in cycle {key[0]}, mode {key[1]}.")
            if end.get("elapsed_ms", 0) < start.get("duration_ms", 0):
                warnings.append(f"Cycle {key[0]}, mode {key[1]} ended early.")
    complete = {(s["cycle"], s["mode"]): s for s in states if s["complete"]}

    def stable(e):
        state = complete.get((e.get("cycle"), e.get("mode")))
        return bool(state and state["start"] + settle * 1000 <= e.get("ms", -1) <= state["end"] - tail * 1000)

    # A spectrum is atomic for analysis: all four bin records and matching metadata.
    spans, chunks = {}, collections.defaultdict(dict)
    for e in events:
        key = (e.get("seq"), e.get("block"))
        if e["kind"] == "span":
            spans[key] = e
        elif e["kind"] == "bins":
            offset = e.get("offset", -1)
            try:
                data = bytes.fromhex(e.get("hex", ""))
                if len(data) != 64 or offset not in (0, 64, 128, 192):
                    raise ValueError()
                if offset in chunks[key]:
                    raise ValueError()
                chunks[key][offset] = (e, data)
            except (ValueError, TypeError):
                warnings.append(f"Invalid/duplicate spectrum chunk at line {e['line']}.")
                chunks[key]["invalid"] = True
    spectra = []
    for key, e in spans.items():
        parts = chunks.pop(key, {})
        frame_context = (e.get("ms"), e.get("cycle"), e.get("mode"))
        if set(parts) != {0, 64, 128, 192} or any(
                (v[0].get("ms"), v[0].get("cycle"), v[0].get("mode")) != frame_context for v in parts.values() if isinstance(v, tuple)):
            warnings.append(f"Incomplete/corrupt spectrum at line {e['line']}; omitted.")
            continue
        spectra.append({**e, **context(e), "bins": list(b"".join(parts[i][1] for i in (0, 64, 128, 192))), "stable": stable(e)})
    if chunks:
        warnings.append(f"{len(chunks)} orphan spectrum chunk groups; metadata missing.")

    # Navigation is deduplicated by receiver epoch; retained values are never forward-filled.
    samples = []
    seen_nav = set()
    for e in events:
        kind = e["kind"]
        if kind in ("rf", "hw", "hw2", "span", "nav"):
            item = {**e, **context(e), "stable": stable(e)}
            if kind == "nav":
                epoch = (e.get("cycle"), e.get("mode"), e.get("tow_ms"))
                if epoch in seen_nav:
                    continue
                seen_nav.add(epoch)
                item["fix_ok"] = int(e.get("fix", 0) in (3, 4) and e.get("flags", 0) & 1 != 0)
            samples.append(item)
    sats = collections.defaultdict(dict)
    for e in events:
        if e["kind"] == "sat":
            sats[(e.get("cycle"), e.get("mode"), e.get("tow_ms"))][(e.get("gnss"), e.get("sv"))] = e
    for group in sats.values():
        first = next(iter(group.values()))
        tracked = [e["cno"] for e in group.values() if e.get("cno", 0) > 0]
        samples.append({**first, **context(first), "kind": "cno", "cno": median(tracked), "tracked": len(tracked),
                        "used": sum(bool(e.get("flags", 0) & 8) for e in group.values()), "stable": stable(first)})

    summary = []
    blocks = sorted({e.get("block", 0) for e in samples if e["kind"] in ("rf", "hw", "span")}) or [0]
    for state in states:
        if not state["complete"]:
            continue
        for block in blocks:
            subset = [e for e in samples if e["stable"] and e.get("cycle") == state["cycle"]
                      and e.get("mode") == state["mode"] and e.get("block", block) == block]
            row = {"label": session["label"], "cycle": state["cycle"], "mode": state["mode"], "block": block}
            row.update(context({"cycle": state["cycle"]}))
            for metric in METRICS:
                row[metric] = median(e[metric] for e in subset if isinstance(e.get(metric), (int, float)))
            row["rf_n"] = sum(e["kind"] in ("rf", "hw") for e in subset)
            row["nav_n"] = sum(e["kind"] == "nav" for e in subset)
            row["fix_percent"] = 100 * statistics.mean(e["fix_ok"] for e in subset if e["kind"] == "nav") if row["nav_n"] else None
            row["spectrum_n"] = sum(e["stable"] and e.get("cycle") == state["cycle"] and e.get("mode") == state["mode"] and e.get("block") == block for e in spectra)
            summary.append(row)
            if row["case"] == -1:
                warnings.append(f"Missing clock profile for cycle {state['cycle']}; settings unknown.")
            if not row["rf_n"]:
                warnings.append(f"No settled RF measurements: cycle {state['cycle']}, mode {state['mode']}, block {block}.")
            elif row["rf_n"] < max(1, (state["end"] - state["start"]) / 1000 - settle - tail - 4):
                warnings.append(f"Sparse RF data: cycle {state['cycle']}, mode {state['mode']}, block {block}.")
            if row["nav_n"] < max(1, (state["end"] - state["start"]) / 1000 - settle - tail - 4):
                warnings.append(f"Sparse navigation data: cycle {state['cycle']}, mode {state['mode']}.")
    satellite_medians = collections.defaultdict(lambda: collections.defaultdict(list))
    for epoch in sats.values():
        for sat in epoch.values():
            if stable(sat):
                key = (sat.get("cycle"), sat.get("mode"))
                satellite_medians[key][(sat.get("gnss"), sat.get("sv"))].append(sat.get("cno", 0))
    # UBX C/N0=0 is unavailable, not a measured 0 dB-Hz signal level.
    satellite_medians = {key: {sv: median(v for v in values if v > 0) or 0 for sv, values in group.items()}
                         for key, group in satellite_medians.items()}
    for row in summary:
        baseline = next((b for b in summary if b["cycle"] == row["cycle"] and b["block"] == row["block"] and b["mode"] == 1), {})
        for metric in ("pga", "noise", "cw", "cno", "fix_percent"):
            row[f"delta_{metric}"] = row[metric] - baseline[metric] if row.get(metric) is not None and baseline.get(metric) is not None else None
        reference = satellite_medians.get((row["cycle"], 1), {})
        active = satellite_medians.get((row["cycle"], row["mode"]), {})
        common = [key for key in reference if reference[key] > 0 and active.get(key, 0) > 0]
        row["matched_satellites"] = len(common)
        row["matched_delta_cno"] = median(active[key] - reference[key] for key in common)
        row["unavailable_reference_sv"] = sum(reference[key] > 0 and active.get(key, 0) <= 0 for key in reference) if active else None
    for error in ERRORS:
        maximum = max((e.get(error, 0) for e in events), default=0)
        if maximum:
            warnings.append(f"{error}: cumulative maximum {maximum}.")
    for e in events:
        if e["kind"] in ("fault", "malformed", "uart_error"):
            details = " ".join(f"{key}={e[key]}" for key in
                               ("component", "filter", "bank", "pdm_hz", "slew", "isr", "clock_faults") if key in e)
            warnings.append(f"line {e['line']}: {e['kind']} {details}".rstrip())
        if e["kind"] == "sync" and e.get("ready") is not True:
            warnings.append(f"Channel synchronization failed in cycle {e.get('cycle')}: ISR {e.get('final_isr', 'unknown')}.")
        if e["kind"] == "ack" and e.get("class") == 6 and e.get("id") == 138 and e.get("ack") == 0:
            warnings.append("M10 rejected optional interference-monitor configuration; jam_state=0 means unknown/disabled.")
        if e["kind"] == "dummy" and e.get("late", 0):
            warnings.append(f"Dummy write pacing missed {e['late']} deadlines in cycle {e.get('cycle')}; achieved rate differs from target.")
    health = [e for e in events if e["kind"] == "health"]
    if any(b.get("ms", 0) - a.get("ms", 0) > 2500 for a, b in zip(health, health[1:])):
        warnings.append("Health log gap >2.5 seconds; check RTT loss or firmware stalls.")
    counts = collections.Counter((e.get("name"), e.get("status")) for e in events if e["kind"] == "capability")
    capabilities = [{"name": k[0], "status": k[1], "count": v}
                    for k, v in sorted(counts.items(), key=lambda item: str(item[0]))]
    for c in capabilities:
        if c["status"] != "ok":
            warnings.append(f"{c['name']}: {c['count']} {c['status']} reports (missing values remain missing).")
    for trial in trials.values():
        if trial.get("mic_mode") == "outside_spec":
            warnings.append(f"{trial.get('name')}: clock lies outside the microphone's specified operating bands; RF results remain useful, audio behaviour is unspecified.")
        if trial.get("duty_ok") is False:
            warnings.append(f"{trial.get('name')}: generated duty cycle is outside the microphone timing specification for this clock rate.")
    return {"label": session["label"], "boot": boot, "receiver": receiver, "states": states,
            "samples": samples, "spectra": spectra, "summary": summary, "trials": list(trials.values()),
            "capabilities": capabilities, "warnings": list(dict.fromkeys(warnings)), "events": events}


def write_report(runs: list[dict], output: Path, settle: float, tail: float):
    payload = {"schema": 1, "settle_s": settle, "tail_s": tail, "modes": MODES, "runs": runs}
    # Escaping '<' prevents log text ending the JSON script element.
    data = json.dumps(payload, separators=(",", ":"), allow_nan=False).replace("<", "\\u003c")
    page = TEMPLATE.replace("__DATA__", data)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(page, encoding="utf-8")
    output.with_suffix(".json").write_text(json.dumps(payload, indent=2, allow_nan=False), encoding="utf-8")
    rows = [row for run in runs for row in run["summary"]]
    with output.with_suffix(".csv").open("w", newline="", encoding="utf-8") as file:
        writer = csv.DictWriter(file, fieldnames=list(rows[0]) if rows else ["label", "cycle", "mode", "block"])
        writer.writeheader()
        writer.writerows(rows)


TEMPLATE = r'''<!doctype html><html lang="en"><meta charset="utf-8">
<title>L4 GNSS RF experiment</title><style>
body{font:15px system-ui;background:#f3f5f7;color:#172b3b;margin:24px auto;max-width:1300px;padding:0 18px}
h1{margin-bottom:8px}h2{margin-top:30px}p{line-height:1.5}canvas{width:100%;background:white;border:1px solid #c5ced5;display:block;margin:10px 0}
#timeline,#spectrum,#frequency{height:300px}#heatmap{height:420px}
table{border-collapse:collapse;background:white;width:100%;font-size:13px}td,th{padding:6px 9px;border-bottom:1px solid #d9e0e5;text-align:right}td:first-child,th:first-child{text-align:left}
select,input,button{font:inherit;margin:5px;padding:5px}label{white-space:nowrap}.scroll{overflow:auto}.warn{background:#fff1d2;padding:12px 20px;max-height:250px;overflow:auto}
.legend{display:flex;gap:18px;flex-wrap:wrap}.note{color:#536575}#tip{min-height:24px;font:13px monospace;white-space:pre-wrap}a{color:#165893}
</style><h1>L4 GNSS RF experiment</h1>
<p>Controlled workloads with the receiver continuously powered. Summaries use completed states, omit the first <b id="settle"></b> seconds and final <b id="tail"></b> seconds, and compare each mode with quiet mode in the same cycle. Missing measurements stay blank.</p>
<div id="legend" class="legend"></div>
<p><label>Run <select id="run"></select></label><label>RF block <select id="block"></select></label>
<label>Clock profile <select id="case"></select></label>
<label>Timeline <select id="metric"></select></label></p>
<p id="identity" class="note"></p><div id="warnings" class="warn"></div>
<h2>Timeline</h2><p class="note">Bands show workload states. Hover for the closest measurement. Gaps are not interpolated.</p>
<canvas id="timeline" height="300"></canvas><div id="tip"></div>
<h2>Coarse spectrum</h2><p class="note">Median settled spectrum for each mode; RF block and frequency grid are kept separate. Raw bins use 0.25 dB/LSB by default (M10 SPG 5.10 R03 and later). These are comparative receiver levels, not calibrated input power.</p>
<label>Grid <select id="grid"></select></label><label>Scale dB/LSB <input id="scale" type="number" min="0.01" step="0.25" value="0.25"></label>
<label>Center bin <input id="centerbin" type="number" min="0" max="255" value="127"></label>
<label><input id="gain" type="checkbox">Subtract PGA for an approximate gain comparison</label>
<label><input id="harmonics" type="checkbox" checked>Mark microphone clock harmonics and GPS L1</label>
<canvas id="spectrum" height="300"></canvas>
<h2>Spectrum over time</h2><p class="note">Each row is a complete 256-bin spectrum, ordered by receive time. Hover for time, state, frequency and raw bin. Row spacing represents records, not elapsed time. Long captures show at most 2000 evenly selected rows; all spectra remain in JSON.</p>
<canvas id="heatmap" height="420"></canvas><div id="heatTip"></div>
<h2>State medians and changes from quiet</h2><p class="note">N RF / SPAN / NAV gives the settled sample counts. C/N0 is the median of each epoch's positive satellite C/N0 values, then the state median. Fix % uses distinct NAV-PVT epochs with a valid 3D fix. Navigation metrics apply to the receiver as a whole.</p>
<div class="scroll"><table id="summary"></table></div>
<h2>Clock profile comparison</h2><p class="note">All profiles for this RF block. Each entry is the median of completed trial medians, with changes paired to that trial's own quiet baseline. Frequencies and edge speeds are never pooled in spectrum plots. A smaller C/N0 loss and PGA reduction are useful indicators; a different PGA alone does not establish improved sensitivity.</p>
<div class="scroll"><table id="clockSummary"></table></div>
<h2>Frequency response</h2><p class="note">Changes from each trial's quiet control, plotted at the actual generated frequency. Matched C/N0 compares the same satellites using positive measurements in both states; reference satellites with no positive active-state measurement are counted separately. This avoids treating loss of weak satellites as an improvement in median C/N0. Frequency dependence alone cannot separate radiated from conducted coupling: microphone operating mode, clock duty cycle and switching current also change.</p>
<label>Response <select id="frequencyMetric"><option value="matched_delta_cno">Matched satellite Δ C/N0 (dB-Hz)</option><option value="delta_pga">Δ PGA (dB)</option><option value="delta_noise">Δ RF noise (receiver units)</option><option value="delta_cw">Δ CW indicator</option></select></label>
<canvas id="frequency" height="300"></canvas><div id="frequencyTip"></div><div id="frequencyLegend" class="legend"></div>
<h2>Generated clock plan</h2><p class="note">All captured profiles. Frequency and PCM cadence use exact clock ratios; displayed values are rounded. Codec rate is the nominal encoder workload setting. Timing flags describe the microphone specification; loaded LOW-speed clock edges still need an oscilloscope check.</p>
<div class="scroll"><table id="clockPlan"></table></div>
<h2>Workload and diagnostic evidence</h2><div class="scroll"><table id="evidence"></table></div>
<p class="note">UART errors, dropped audio and missing log chunks can invalidate comparisons. The receiver's AGC and acquisition history carry between states. Compare several cycles and repeat with the same antenna, probe, supply, card and orientation. State 1 following recording also shows recovery. I/Q are receiver imbalance/magnitude statistics, not raw I/Q samples.</p>
<p class="note">Protocol references: <a href="https://content.u-blox.com/sites/default/files/u-blox-M10-SPG-5.10_InterfaceDescription_UBX-21035062.pdf">M10 SPG 5.10 R03</a> and <a href="https://content.u-blox.com/sites/default/files/products/documents/u-blox8-M8_ReceiverDescrProtSpec_UBX-13003221.pdf">M8</a>. SPG 5.00 used center bin 128 and documented amplitude differently; change the controls when analysing that firmware.</p>
<script id="data" type="application/json">__DATA__</script><script>
const D=JSON.parse(document.querySelector('#data').textContent),$=id=>document.getElementById(id);
const colors=['#8995a1','#167d8d','#b34a49','#8d61ab','#d38713','#2760bb','#a35f16','#538431'];
const metrics={pga:'PGA (dB)',noise:'RF noise (receiver units)',cw:'CW indicator (0–255)',agc:'AGC count',jam_state:'Jamming state',ofs_i:'I imbalance',ofs_q:'Q imbalance',mag_i:'I magnitude',mag_q:'Q magnitude',sv:'Satellites in navigation',fix_ok:'Valid 3D fix (0/1)',cno:'Satellite C/N0 median (dB-Hz)'};
function el(tag,text){let e=document.createElement(tag);e.textContent=text;return e}
$('settle').textContent=D.settle_s;$('tail').textContent=D.tail_s;
D.runs.forEach((r,i)=>$('run').append(new Option(r.label,i)));
Object.entries(metrics).forEach(([k,v])=>$('metric').append(new Option(v,k)));
let series=[],heatRows=[];
const finite=v=>typeof v==='number'&&Number.isFinite(v),fmt=v=>finite(v)?Number(v.toFixed(2)).toString():'—';
const extent=a=>a.length?a.reduce(([lo,hi],v)=>[Math.min(lo,v),Math.max(hi,v)],[Infinity,-Infinity]):[0,1];
const med=a=>{a=[...a].sort((a,b)=>a-b);return a.length?(a[Math.floor((a.length-1)/2)]+a[Math.ceil((a.length-1)/2)])/2:null};
const gridKey=s=>[s.center_hz,s.span_hz,s.res_hz].join('/');
function run(){return D.runs[+$('run').value]}
function selected(e){return e.case===+$('case').value}
const precise=(v,n=6)=>finite(v)?Number(v.toFixed(n)).toString():'—';
function profileName(e){return (e.pdm_hz?precise(e.pdm_hz/1e6)+' MHz':'unknown')+' / '+e.slew}
function canvas(id){let c=$(id),h=c.clientHeight;c.width=Math.round(c.clientWidth*devicePixelRatio);c.height=Math.round(h*devicePixelRatio);let g=c.getContext('2d');g.scale(devicePixelRatio,devicePixelRatio);return [c,g,c.clientWidth,h]}
function axes(g,w,h,xlo,xhi,ylo,yhi,xlabel){let p={l:65,r:w-20,t:20,b:h-35};g.font='12px system-ui';g.fillStyle='#334';g.strokeStyle='#dce2e7';for(let i=0;i<=4;i++){let y=p.b-(p.b-p.t)*i/4;g.beginPath();g.moveTo(p.l,y);g.lineTo(p.r,y);g.stroke();g.fillText(fmt(ylo+(yhi-ylo)*i/4),3,y+4);let x=p.l+(p.r-p.l)*i/4;g.fillText(fmt(xlo+(xhi-xlo)*i/4),x-15,h-16)}g.fillText(xlabel,w/2,h-2);p.x=x=>p.l+(x-xlo)/(xhi-xlo||1)*(p.r-p.l);p.y=y=>p.b-(y-ylo)/(yhi-ylo||1)*(p.b-p.t);return p}
function table(id,heads,rows){let t=$(id);t.replaceChildren();let head=document.createElement('tr');heads.forEach(h=>head.append(el('th',h)));t.append(head);rows.forEach(row=>{let tr=document.createElement('tr');row.forEach(v=>tr.append(el('td',v)));t.append(tr)})}
function updateRun(){let r=run(),blocks=[...new Set([...r.samples,...r.spectra].map(e=>e.block).filter(v=>v!==undefined))].sort();$('block').replaceChildren(...(blocks.length?blocks:[0]).map(b=>new Option(b,b)));let profiles=[...new Map(r.states.map(s=>[s.case,s])).values()].sort((a,b)=>a.case-b.case);$('case').replaceChildren(...profiles.map(s=>new Option(profileName(s),s.case)));$('legend').replaceChildren();for(let i of [...new Set(r.states.map(s=>s.mode))].sort()){let e=el('span',i+' '+D.modes[i]);e.style.color=colors[i];$('legend').append(e)}let b=r.boot,v=r.receiver;$('identity').textContent=JSON.stringify({boot:b,generation:v.generation,baud:v.baud});$('warnings').replaceChildren(...(r.warnings.length?r.warnings:['No quality warnings detected; hardware validation is still required.']).map(w=>el('p',w)));updateBlock()}
function updateBlock(){let r=run(),block=+$('block').value,grids=[...new Set(r.spectra.filter(s=>s.block===block&&selected(s)).map(gridKey))];$('grid').replaceChildren(...grids.map(k=>new Option(k,k)));redraw()}
function redraw(){let r=run(),block=+$('block').value,key=$('metric').value;let [c,g,w,h]=canvas('timeline');
series=r.samples.filter(e=>selected(e)&&(e.block===undefined||e.block===block)&&finite(e[key]));let all=r.samples.filter(e=>selected(e)&&finite(e.ms));let [xlo,xhi]=extent(all.map(e=>e.ms/1000));
let [lo,hi]=extent(series.map(e=>e[key]));if(lo===hi){lo-=1;hi+=1}let p=axes(g,w,h,xlo,xhi,lo,hi,'monotonic seconds');
for(let s of r.states.filter(selected)){g.fillStyle=colors[s.mode]+'20';let a=p.x(s.start/1000),b=p.x((s.end??xhi*1000)/1000);g.fillRect(a,p.t,b-a,p.b-p.t)}
for(let e of series){g.fillStyle=colors[e.mode]||colors[0];g.beginPath();g.arc(p.x(e.ms/1000),p.y(e[key]),e.stable?2.5:1.5,0,7);g.fill()}
c.onmousemove=e=>{let rect=c.getBoundingClientRect(),x=e.clientX-rect.left,t=xlo+(x-p.l)/(p.r-p.l)*(xhi-xlo);let near=series.reduce((a,b)=>!a||Math.abs(b.ms/1000-t)<Math.abs(a.ms/1000-t)?b:a,null);$('tip').textContent=near?JSON.stringify(near):'No measurements'};
let rows=r.summary.filter(s=>s.block===block&&selected(s));table('summary',['Trial / mode','N RF / SPAN / NAV','PGA / Δ dB','Noise / Δ','CW / Δ','AGC','I ofs / mag','Q ofs / mag','SV','Fix % / Δ pp','C/N0 / Δ'],rows.map(s=>[s.cycle+' / '+s.mode+' '+D.modes[s.mode],[s.rf_n,s.spectrum_n,s.nav_n].join(' / '),fmt(s.pga)+' / '+fmt(s.delta_pga),fmt(s.noise)+' / '+fmt(s.delta_noise),fmt(s.cw)+' / '+fmt(s.delta_cw),fmt(s.agc),fmt(s.ofs_i)+' / '+fmt(s.mag_i),fmt(s.ofs_q)+' / '+fmt(s.mag_q),fmt(s.sv),fmt(s.fix_percent)+' / '+fmt(s.delta_fix_percent),fmt(s.cno)+' / '+fmt(s.delta_cno)]));
let grouped=new Map();for(let s of r.summary.filter(s=>s.block===block)){let k=s.case+'/'+s.mode;if(!grouped.has(k))grouped.set(k,[]);grouped.get(k).push(s)}let comparison=[...grouped.values()].sort((a,b)=>a[0].case-b[0].case||a[0].mode-b[0].mode);table('clockSummary',['Clock / GPIO slew','Phase','Trials','Δ PGA dB','Matched Δ C/N0 dB-Hz','Matched SV','Unavailable reference SV','Δ CW','Fix %'],comparison.map(a=>[profileName(a[0]),D.modes[a[0].mode],a.length,...['delta_pga','matched_delta_cno','matched_satellites','unavailable_reference_sv','delta_cw','fix_percent'].map(k=>fmt(med(a.map(s=>s[k]).filter(finite))))]));
let profiles=[...new Map(r.states.map(s=>[s.case,s])).values()].sort((a,b)=>a.case-b.case);table('clockPlan',['Target MHz','Actual MHz','Error ppm','SYSCLK ÷','Slew','Duty % range','PCM Hz','Codec Hz','FOSR / IOSR','Mic mode','Duty timing'],profiles.map(s=>[precise(s.requested_hz/1e6),precise(s.pdm_hz/1e6),fmt(s.clock_error_ppm),s.divider??'—',s.slew,fmt(s.duty_min_percent)+'–'+fmt(s.duty_max_percent),fmt(s.rate_hz),fmt(s.codec_rate),[s.fosr,s.iosr].join(' / '),s.mic_mode,s.duty_ok===true?'within limit':s.duty_ok===false?'outside spec':'unreported']));
let evidence=r.events.filter(e=>['trial','mic','sync','fault','registers','end','cpu','dummy','codec','capability'].includes(e.kind));table('evidence',['Record','Cycle / mode','Values'],evidence.map(e=>[e.kind,(e.cycle??'')+' / '+(e.mode??''),JSON.stringify(e)]));drawFrequency();drawSpectrum()}
function drawFrequency(){let r=run(),key=$('frequencyMetric').value,groups=new Map();for(let s of r.summary.filter(s=>s.block===+$('block').value&&s.mode!==1&&finite(s.pdm_hz)&&finite(s[key]))){let k=s.mode+'/'+s.slew;if(!groups.has(k))groups.set(k,new Map());let byFrequency=groups.get(k);if(!byFrequency.has(s.pdm_hz))byFrequency.set(s.pdm_hz,[]);byFrequency.get(s.pdm_hz).push(s)}let lines=[...groups].map(([k,v])=>({mode:+k.split('/')[0],slew:k.split('/')[1],points:[...v].map(([hz,a])=>({hz,value:med(a.map(s=>s[key])),trials:a.length,matched:med(a.map(s=>s.matched_satellites).filter(finite)),unavailable:med(a.map(s=>s.unavailable_reference_sv).filter(finite))})).sort((a,b)=>a.hz-b.hz)}));let [c,g,w,h]=canvas('frequency'),points=lines.flatMap(s=>s.points);$('frequencyLegend').replaceChildren();if(!points.length){g.fillText('No completed paired measurements for this response.',30,40);c.onmousemove=null;$('frequencyTip').textContent='';return}let [xl,xh]=extent(points.map(s=>s.hz/1e6)),[yl,yh]=extent([0,...points.map(s=>s.value)]);if(xl===xh){xl-=.1;xh+=.1}if(yl===yh){yl--;yh++}let pad=(yh-yl)*.08,p=axes(g,w,h,xl,xh,yl-pad,yh+pad,'actual microphone clock (MHz)');for(let line of lines){g.strokeStyle=colors[line.mode];g.fillStyle=colors[line.mode];g.setLineDash(line.slew==='low'?[]:line.slew==='medium'?[7,4]:[2,3]);g.beginPath();line.points.forEach((s,i)=>i?g.lineTo(p.x(s.hz/1e6),p.y(s.value)):g.moveTo(p.x(s.hz/1e6),p.y(s.value)));g.stroke();for(let s of line.points){g.beginPath();g.arc(p.x(s.hz/1e6),p.y(s.value),3,0,7);g.fill()}let label=el('span',D.modes[line.mode]+' / '+line.slew);label.style.color=colors[line.mode];$('frequencyLegend').append(label)}g.setLineDash([]);c.onmousemove=e=>{let b=c.getBoundingClientRect(),x=e.clientX-b.left,y=e.clientY-b.top,near=null;for(let line of lines)for(let s of line.points){let d=Math.hypot(p.x(s.hz/1e6)-x,p.y(s.value)-y);if(!near||d<near.distance)near={...s,mode:line.mode,slew:line.slew,distance:d}}$('frequencyTip').textContent=near?`${D.modes[near.mode]} / ${near.slew}: ${precise(near.hz/1e6)} MHz; ${key}=${fmt(near.value)}; trials=${near.trials}; matched SV=${fmt(near.matched)}; unavailable reference SV=${fmt(near.unavailable)}`:''}}
function drawSpectrum(){let r=run(),block=+$('block').value,grid=$('grid').value,scale=+$('scale').value||.25,center=+$('centerbin').value,adjust=$('gain').checked;
heatRows=r.spectra.filter(s=>selected(s)&&s.block===block&&gridKey(s)===grid);let settled=heatRows.filter(s=>s.stable),source=heatRows[0];if(heatRows.length>2000){let all=heatRows;heatRows=Array.from({length:2000},(_,i)=>all[Math.round(i*(all.length-1)/1999)])}let [c,g,w,h]=canvas('spectrum');if(!source){g.fillText('No complete spectra. M8 may not support MON-SPAN.',30,40);canvas('heatmap');return}
let groups=[];for(let mode of [...new Set(settled.map(s=>s.mode))].sort()){let a=settled.filter(s=>s.mode===mode);if(a.length)groups.push({mode,y:Array.from({length:256},(_,i)=>med(a.map(s=>s.bins[i]*scale-(adjust?s.pga:0))))})}
let xs=Array.from({length:256},(_,i)=>(source.center_hz+source.span_hz*(i-center)/256)/1e6),ys=groups.flatMap(g=>g.y);let lo=ys.length?Math.min(...ys):0,hi=ys.length?Math.max(...ys):1;if(lo===hi)hi++;
let p=axes(g,w,h,xs[0],xs[255],lo,hi,adjust?'MHz / relative level minus PGA':'MHz / receiver spectrum dB');
if($('harmonics').checked){let f=source.pdm_hz;if(f){for(let n=Math.ceil(xs[0]*1e6/f);n*f<=xs[255]*1e6;n++){let x=p.x(n*f/1e6);g.strokeStyle=n%2?'#75808a90':'#75808a30';g.setLineDash([3,4]);g.beginPath();g.moveTo(x,p.t);g.lineTo(x,p.b);g.stroke();if(n%2){g.fillStyle='#65717a';g.fillText(n+'×',x+2,p.t+12)}}}let x=p.x(1575.42);if(x>=p.l&&x<=p.r){g.strokeStyle='#ae2525';g.setLineDash([6,4]);g.beginPath();g.moveTo(x,p.t);g.lineTo(x,p.b);g.stroke();g.fillStyle='#ae2525';g.fillText('GPS L1',x+3,p.b-5)}g.setLineDash([])}
for(let group of groups){g.strokeStyle=colors[group.mode];g.beginPath();group.y.forEach((v,i)=>i?g.lineTo(p.x(xs[i]),p.y(v)):g.moveTo(p.x(xs[i]),p.y(v)));g.stroke()}
let [hc,hg,hw,hh]=canvas('heatmap'),left=65,right=hw-20,top=20,bottom=hh-35;let image=hg.createImageData(256,Math.max(1,heatRows.length));let [vmin,vmax]=extent(heatRows.flatMap(s=>s.bins.map(v=>v*scale-(adjust?s.pga:0))));
heatRows.forEach((s,j)=>s.bins.forEach((v,i)=>{let z=(v*scale-(adjust?s.pga:0)-vmin)/(vmax-vmin||1),o=(j*256+i)*4;image.data[o]=Math.round(255*z);image.data[o+1]=Math.round(180*(1-Math.abs(z-.5)*2));image.data[o+2]=Math.round(255*(1-z));image.data[o+3]=255}));let off=document.createElement('canvas');off.width=256;off.height=image.height;off.getContext('2d').putImageData(image,0,0);hg.imageSmoothingEnabled=false;hg.drawImage(off,left,top,right-left,bottom-top);hg.fillStyle='#334';hg.font='12px system-ui';hg.fillText(xs[0].toFixed(3)+' MHz',left,hh-10);hg.fillText(xs[255].toFixed(3)+' MHz',right-85,hh-10);hg.fillText(fmt(vmin)+' to '+fmt(vmax)+' dB',left,12);
hc.onmousemove=e=>{let b=hc.getBoundingClientRect(),i=Math.floor((e.clientX-b.left-left)/(right-left)*256),j=Math.floor((e.clientY-b.top-top)/(bottom-top)*heatRows.length),s=heatRows[j];$('heatTip').textContent=s&&i>=0&&i<256?`t=${s.ms/1000}s cycle=${s.cycle} mode=${s.mode} bin=${i} MHz=${xs[i].toFixed(6)} raw=${s.bins[i]} PGA=${s.pga}dB`:''}}
$('run').onchange=updateRun;$('case').onchange=updateBlock;$('block').onchange=updateBlock;$('metric').onchange=redraw;$('frequencyMetric').onchange=drawFrequency;['grid','scale','centerbin','gain','harmonics'].forEach(id=>$(id).onchange=drawSpectrum);window.onresize=redraw;updateRun();
</script></html>'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logs", type=Path, nargs="+")
    parser.add_argument("-o", "--output", type=Path, required=True)
    parser.add_argument("--label", action="append", help="Run label; repeat once per input log")
    parser.add_argument("--settle-seconds", type=float, default=3)
    parser.add_argument("--tail-seconds", type=float, default=1)
    args = parser.parse_args()
    if args.label and len(args.label) != len(args.logs):
        parser.error("Supply one --label per input log.")
    if not all(math.isfinite(x) and x >= 0 for x in (args.settle_seconds, args.tail_seconds)):
        parser.error("settle/tail seconds must be finite and nonnegative")
    runs = []
    for i, path in enumerate(args.logs):
        label = args.label[i] if args.label else path.stem
        runs.extend(analyse(s, args.settle_seconds, args.tail_seconds) for s in parse(read_text(path), label))
    if not runs:
        parser.error("No RFTEST records found. Use decoded probe-rs target output, not binary RTT data.")
    write_report(runs, args.output, args.settle_seconds, args.tail_seconds)
    print(f"Wrote {args.output}, {args.output.with_suffix('.json')} and {args.output.with_suffix('.csv')}")
    print(f"{len(runs)} boot sessions; {sum(len(r['summary']) for r in runs)} state/block summaries; "
          f"{sum(len(r['warnings']) for r in runs)} quality warnings")


if __name__ == "__main__":
    main()
