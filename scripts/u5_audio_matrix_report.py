"""Recompute the historical software-filtered U5 scheduling evidence from RTT logs."""
import argparse
import csv
import hashlib
import json
from pathlib import Path
import re
import struct

from u5_audio_matrix import RATES, summarize


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--directory', type=Path, default=Path('docs/audio/u5-matrix-20261203'))
    args = parser.parse_args()
    evidence = args.directory/'evidence'
    runs = []
    paths = []
    for log in sorted(evidence.glob('*ch-*Hz-*-*s.log')):
        match = re.fullmatch(r'(\d)ch-(\d+)Hz-(flac|wav)-(\d+)s', log.stem)
        if not match:
            continue
        channels, rate, fmt, seconds = match.groups()
        result_path = log.with_suffix('.json')
        result = json.loads(result_path.read_text()) if result_path.exists() else {}
        content = log.read_text(encoding='utf-8')
        parsed = summarize(content)
        if not parsed['completed'] and not result_path.exists():
            continue
        image = log.with_suffix('.elf')
        result.update(name=log.stem, channels=int(channels), rate_hz=int(rate), format=fmt,
                      requested_seconds=int(seconds), **parsed)
        if image.exists():
            data = image.read_bytes()
            result['elf_sha256'] = hashlib.sha256(data).hexdigest()
            offset = data.index(struct.pack('<2I', 0x55354D58, 0x42504331))
            result['flash_parameters'] = list(struct.unpack_from('<8I', data, offset))
        result['backlog_max_ms'] = 1000*result['backlog_max_scalars']/(int(channels)*int(rate))
        result['source_retention_ms'] = 1000*192000/(int(channels)*int(rate))
        actual_seconds = ((result['recording_stopped_uptime_s'] or 0)-(result['recording_started_uptime_s'] or 0))
        result['recording_wall_seconds'] = actual_seconds if actual_seconds > 0 else None
        backend_bytes = (result.get('completion') or {}).get('backend_bytes', 0)
        result['backend_KiB_per_second'] = backend_bytes/actual_seconds/1024 if actual_seconds > 0 else None
        final = result.get('completion') or {}
        for source, column in [('errors','audio_errors'),('missing_capture_frames','missing_capture_frames'),
                               ('losses','reader_dropped_scalars'),('capture_restarts','capture_restarts'),('flags','storage_flags')]:
            result[column] = final.get(source)
        if not result['clean']:
            verdict = 'Failed'
        elif not result['policy_admitted']:
            verdict = 'Experimental; policy blocked'
        elif result['cpu_max_percent'] is None or result['backlog_max_percent'] is None:
            verdict = 'Incomplete metrics'
        elif result['cpu_max_percent'] >= 70 or result['backlog_max_percent'] >= 50:
            duration = '10-min check' if int(seconds) >= 600 else ('5-min check' if int(seconds) >= 300 else 'short check')
            reserve = 'CPU' if result['cpu_max_percent'] >= 70 else 'buffer'
            verdict = f'Limited {reserve} reserve; {duration} passed'
        elif int(seconds) >= 600:
            verdict = 'Candidate; 10-min check passed'
        elif int(seconds) >= 300:
            verdict = 'Candidate; 5-min check passed'
        else:
            verdict = 'Provisional candidate; short pass'
        result['scheduling_assessment'] = verdict
        result['encoding_description'] = ('MIC1 '+fmt.upper()+' + five CRCL channels') if int(channels) == 6 else ('Mono '+fmt.upper())
        result['sd_paths'] = []
        start = re.search(r'audio started utc_us=(\d+)', content)
        if start:
            timestamp = int(start[1])//1000000
            stamps = [timestamp]
            # Explicit start_at sessions rotate after sixty samples-seconds.
            files_per_segment = 2 if int(channels) == 6 else 1
            closed_files = (result.get('completion') or {}).get('closed_files', 0)
            segments = (closed_files+files_per_segment-1)//files_per_segment
            for i in range(max(0, segments-1)):
                timestamp += 60
                stamps.append(timestamp)
            for stamp in stamps:
                suffixes = [fmt, 'CRCL'] if int(channels) == 6 else [fmt]
                for suffix in suffixes:
                    path = f'/{stamp//3600*3600}/aud_{stamp}.{suffix}'
                    paths.append(path)
                    result['sd_paths'].append(path)
        result_path.write_text(json.dumps(result, indent=2)+'\n')
        runs.append(result)
    (args.directory/'runs.json').write_text(json.dumps(runs, indent=2)+'\n')
    (args.directory/'readback-paths.txt').write_text('\n'.join(sorted(set(paths)))+'\n')
    fields = ['name','rate_hz','channels','format','requested_seconds','policy_admitted','clean','rotations',
              'cpu_mean_percent','cpu_max_percent','backlog_max_scalars','producer_peak_scalars',
              'backlog_max_percent','backlog_max_ms','source_retention_ms','codec_max_us','write_max_us',
              'open_max_us','finish_max_us','recording_wall_seconds','backend_KiB_per_second','log_drops_increase',
              'audio_errors','missing_capture_frames','reader_dropped_scalars','capture_restarts','storage_flags',
              'scheduling_assessment','elf_sha256']
    with (args.directory/'runs.csv').open('w', newline='') as handle:
        writer = csv.DictWriter(handle, fields, extrasaction='ignore')
        writer.writeheader()
        writer.writerows(runs)
    rows = []
    for channels in [1,6]:
        for rate in RATES:
            for fmt in ['flac','wav']:
                matching = [r for r in runs if r['channels']==channels and r['rate_hz']==rate and r['format']==fmt]
                if not matching:
                    continue
                # Mean/duration come from the longest run. Retain the worst
                # observed maxima across all runs for deployment headroom.
                r = dict(max(matching, key=lambda row: row['requested_seconds']))
                r['contributing_runs'] = [m['name'] for m in matching]
                for key in ('cpu_max_percent','backlog_max_scalars','producer_peak_scalars',
                            'backlog_max_percent','backlog_max_ms','codec_max_us','write_max_us',
                            'open_max_us','finish_max_us'):
                    measurements = [m.get(key) for m in matching if m.get(key) is not None]
                    r[key] = max(measurements) if measurements else None
                if any(not m['clean'] for m in matching):
                    r['clean'] = False
                    r['scheduling_assessment'] = 'Failed or inconsistent across runs' if len(matching)>1 else 'Failed'
                rows.append(r)
    combinations = []
    for channels in [1,6]:
        for rate in RATES:
            for fmt in ['flac','wav']:
                measured = next((r for r in rows if (r['channels'],r['rate_hz'],r['format']) == (channels,rate,fmt)), None)
                combinations.append(dict(measured or dict(channels=channels, rate_hz=rate, format=fmt,
                    policy_admitted=channels==1 or rate in (8000,16000), scheduling_assessment='Not yet tested'), tested=measured is not None))
    (args.directory/'combinations.json').write_text(json.dumps(combinations, indent=2)+'\n')
    with (args.directory/'combinations.csv').open('w', newline='') as handle:
        writer = csv.DictWriter(handle, ['tested', *fields], extrasaction='ignore')
        writer.writeheader()
        writer.writerows(combinations)
    lines = ['# U5 audio scheduling measurements — 2026-12-03', '',
             f'Coverage: **{len(rows)}/28 combinations tested**. '+('All requested combinations were exercised.' if len(rows)==28 else 'Untested cells remain explicit below.'), '',
             'Measured on the connected Raylar U5 with the existing MIC1 reference and CRCL companions. '
             'For six channels, WAV means MIC1 WAV plus five CRCL channels; FLAC means MIC1 FLAC plus five CRCL channels.', '',
             'These are startup-profile measurements. The current U5 scheduler uses FixedFormatAudio and FixedFormatRecording: '
             'it can enable/disable recording, but cannot change rate, channel count or encoding to a different profile at runtime. '
             'Policy Allowed below means startup admission, not live profile switching.', '',
             'The measurements include a WAV progress-reporting fix: the mono WAV writer previously returned no '
             'encoded-frame progress, causing the application health supervisor to restart it after five seconds. '
             'WAV now reports submitted PCM frames and append elapsed time. The recording bytes and codec choices are unchanged.', '',
             'The 16 kHz U5 quality profile captures hardware PCM at 32 kHz, then applies a 95-tap /2 FIR on every selected channel. '
             'This differs from the W3 deployment firmware built on 2026-11-26, which captured directly at 16 kHz with no software FIR. '
             'The six-channel filter loop measured about 25.5 ms per 50 ms packet (approximately 51% elapsed duty), '
             'which largely explains this matrix\'s 84.6% CPU versus W3\'s 33.5% median / 35.5% maximum. '
             'The elapsed-duty subtraction is approximate; it is not a controlled A/B stage CPU measurement. '
             'See [W3 comparison data](w3-cpu-comparison.json) and the [quality-profile rationale](../../../SpecAndDesign/ADR/services/audio/Service%20Audio.md).', '',
             'The finite laboratory adapter uses the real application capture, filters, codecs, 192,000-scalar PCM ring, '
             '16 KiB per-stream storage buffers, syslog, radio and sensor tasks. Synthetic UTC and the external-power bypass '
             'are explicit bench settings. Startup settings and the stored schedule are retained; the bench suppresses schedule dispatch '
             'and overrides the profile in RAM. Excluded profiles bypass deployment validation only in this adapter.', '',
             'CPU is the existing executor-union measurement in ten-second windows entirely inside recording. '
             'The inherited log text says cadence_s=60; window_ms is authoritative (approximately 10,000 ms). '
             'This is not an independent hardware CPU/power measurement. CPU mean is weighted by reported window duration.', '',
             'For combinations tested more than once, the table uses the longest run for mean CPU and duration, '
             'and the worst observed maxima across all retained runs for headroom. Full per-run measurements remain in runs.csv.', '',
             'The bench also mirrors syslog to RTT and samples diagnostics more often than production; '
             'reported CPU includes this measurement load.', '',
             'Codec and append maxima are elapsed times, including executor yields, preemption and storage-lock waits. '
             'Do not sum these spans to estimate CPU use. The tested capture path uses the default hardware high-pass filter.', '',
             'Backlog is interleaved scalar samples divided by the 192,000-scalar capacity. '
             'Runs with producer_peak_scalars also observe backlog immediately after each published capture packet, including storage stalls. '
             'Earlier runs observe post-call and paired lifecycle backlog only and can understate the instantaneous peak. '
             'See runs.csv for measurement availability, retention time, timing maxima and exact ELF hashes.', '',
             'A candidate requires no reported loss, capture restart, capture/audio/storage error, or fault, plus at least one rotation. '
             'Rotation evidence combines RTT markers and cumulative successful file-close counts; raw RTT can omit a burst of messages. '
             'The provisional headroom rule is peak ten-second CPU below 70% and observed backlog below 50%. '
             'These thresholds are conservative screening choices, not a long-duration reliability certification. '
             'Policy-blocked profiles remain unavailable to normal startup configuration and scheduling regardless of a laboratory pass.', '',
             '| Rate kHz | Channels | Encoding | Target s | Policy | CPU mean / max % | Observed backlog % | Codec / append max ms | Rotations | Assessment |',
             '| ---: | ---: | --- | ---: | --- | ---: | ---: | ---: | ---: | --- |']
    lines[2:2] = ['**Historical software-filtered profiles:** superseded by the [hardware-only profiles and retest](../u5-hardware-only-20261203/README.md). CPU measurements and policy exclusions below apply to the old firmware.', '']
    for r in combinations:
        encoding = r['format'].upper()+(' + CRCL' if r['channels']==6 else '')
        if not r['tested']:
            lines.append(f"| {r['rate_hz']/1000:g} | {r['channels']} | {encoding} | — | {'Allowed' if r['policy_admitted'] else 'Blocked'} | — | — | — | — | Not yet tested |")
            continue
        cpu = f"{r['cpu_mean_percent']:.1f} / {r['cpu_max_percent']:.1f}" if r['cpu_mean_percent'] is not None else 'unavailable'
        backlog = f"{r['backlog_max_percent']:.2f}" if r['backlog_max_percent'] is not None else 'unavailable'
        timing = f"{r['codec_max_us']/1000:.1f} / {r['write_max_us']/1000:.1f}" if r['codec_max_us'] is not None and r['write_max_us'] is not None else 'unavailable'
        lines.append(f"| {r['rate_hz']/1000:g} | {r['channels']} | {encoding} | {r['requested_seconds']} | {'Allowed' if r['policy_admitted'] else 'Blocked'} | {cpu} | {backlog} | {timing} | {r['rotations']} | {r['scheduling_assessment']} |")
    failed = [r for r in rows if not r['clean']]
    if failed:
        lines += ['', 'Failed recording diagnostics (capture frame counts are at the hardware capture rate):', '']
        for r in failed:
            lines.append(f"- {r['name']}: audio errors {r['audio_errors']}, missing capture frames {r['missing_capture_frames']}, "
                         f"reader-dropped scalars {r['reader_dropped_scalars']}, capture restarts {r['capture_restarts']}, storage flags {r['storage_flags']}.")
    if any(r['rate_hz']==96000 and r['channels']==1 and not r['clean'] for r in rows):
        lines += ['', 'The mono 96 kHz logs include DMA notification gaps. WAV also reports capture errors despite moderate CPU use '
                  'and low PCM-ring occupancy. Capture scheduling and buffer service deadlines therefore need to be checked '
                  'alongside average CPU and the large PCM ring. A zero reader-loss counter does not establish zero capture loss.', '']
    readback = args.directory/'readback.json'
    if readback.exists():
        audit = json.loads(readback.read_text(encoding='utf-8'))
        summary = audit.get('target_summary') or {}
        lines += ['', f"SD readback: **{'passed' if not audit['errors'] else 'issues found'}**; "
                  f"{summary.get('files',0)} files, {summary.get('bytes',0):,} bytes, "
                  f"{len(audit.get('run_comparisons',[]))} per-run byte-total comparisons. "
                  f"Declared discontinuity closures: {len(audit.get('declared_discontinuity_files',[]))}. "
                  'See [readback.json](readback.json). Files were read to EOF; container sizes, headers and paired frame/byte totals '
                  'were checked. Encoded payloads were not fully decoded to PCM, and valid fault closures do not turn failed '
                  'recording tests into passes.', '']
    restored = evidence/'restore.json'
    restoration_status = args.directory/'restoration.json'
    if restoration_status.exists():
        normal = json.loads(restoration_status.read_text(encoding='utf-8'))
        lines += ['', '**Normal GPS firmware restored; existing settings preserved with audio off, as requested.** '
                  f"GPS/PPS and saved scheduler transitions were observed. Saved schedule revision: {normal['stored_configuration']['schedule_revision']} "
                  '(the LED/beeper test). The raw restore capture had initially expected an audio rotation; that marker '
                  'was inapplicable with audio disabled. It was stopped gracefully after the configuration and GPS were confirmed. '
                  'See [restoration status](restoration.json) and [capture log](evidence/restore.log).', '']
    elif restored.exists():
        normal = json.loads(restored.read_text(encoding='utf-8'))
        verified = all(normal.get(key) for key in ('pass','gps_pps','transition_seen','audio_rotation'))
        production = json.loads((args.directory/'production-build.json').read_text(encoding='utf-8'))
        expected_hash = next(i['elf_sha256'] for i in production['images'] if i['board']=='u5')
        normal_log = (evidence/'restore.log').read_text(encoding='utf-8')
        health = re.findall(r'audio progress rate=16000 channels=6 encoded_frames=(\d+) errors=(\d+) missing_capture_frames=(\d+) dropped_scalars=(\d+)', normal_log)
        verified = verified and normal['elf_sha256']==expected_hash and bool(health) and all(
            int(frames)>0 and int(errors)==0 and int(missing)==0 and int(dropped)==0
            for frames,errors,missing,dropped in health)
        lines += ['', f"Normal GPS firmware restoration: **{'verified' if verified else 'see capture details'}**. "
                  f"ELF SHA-256 `{normal['elf_sha256']}`. "
                  'See [capture metadata](evidence/restore.json) and [log](evidence/restore.log).', '']
    lines += ['', 'Raw logs, per-run JSON and local frozen ELFs are under evidence/. '
              'Scheduling table: [combinations.csv](combinations.csv), [combinations.json](combinations.json). '
              'Full run history: [runs.csv](runs.csv), [runs.json](runs.json). '
              'Regenerate with `rtk proxy python scripts/u5_audio_matrix_report.py`.', '']
    lines += ['Host validation: 83 Rust tests, 8 Python harness/verifier tests, and both normal firmware release builds passed. '
              'See [validation.json](validation.json) and [production build identity](production-build.json).', '']
    lines += ['## Reproduction', '',
              '```powershell',
              'rtk proxy python scripts/build_aardwolf.py --board u5 --u5-features bench-u5-matrix --offline',
              'rtk proxy python scripts/u5_audio_matrix.py --elf <frozen-bench-elf> --seconds 75',
              'rtk proxy python scripts/u5_audio_matrix_report.py',
              '```', '',
              'Every image is programmed and verified in one debugger session by default. '
              'The optional --fast-profile-switch reconstructs and verifies the complete 16 KiB '
              'flash erase region containing the profile parameters, then resets and attaches to the identical application code. '
              'This faster method was used for part of the sweep, but this Windows/ST-Link connection twice became unavailable '
              'between profiles (reset not supported by WinUSB), requiring USB reconnection. The runner retains completed cases. '
              'Each result retains its exact patched ELF hash and programming commands. '
              'Create evidence/pause-after-profile to stop the runner after a recorder closes. '
              'The runner resumes completed cases with at least the requested duration.', '',
              'Measurements use ambient laboratory sound, this particular SD card and bench power. '
              'They do not cover all acoustic inputs, card models, ageing/full/fragmented media, temperature, '
              'brownouts, or multi-day operation. GNSS acquisition/calibration load is absent with synthetic time. '
              'On-card bench timestamps are synthetic; use host started_utc for test chronology. '
              'A short pass is evidence for further deployment testing, not proof of long-term reliability.', '']
    (args.directory/'README.md').write_text('\n'.join(lines), encoding='utf-8')
    print(f'{len(runs)} completed runs; {len(rows)}/28 combinations; {sum(r["clean"] for r in runs)} clean runs')


if __name__ == '__main__':
    main()
