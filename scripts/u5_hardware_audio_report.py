"""Summarize hardware-only U5 evidence without reusing retired FIR measurements."""
import argparse
import csv
import json
from pathlib import Path


def read(path, fallback):
    return json.loads(path.read_text(encoding='utf-8')) if path.exists() else fallback


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--directory', type=Path, required=True)
    args = parser.parse_args()
    root = args.directory
    runs = read(root / 'runs.json', [])
    rpc = read(root / 'recordings/validation.json', {})
    decoded = {r['rate_hz'] for r in rpc.get('recordings', [])
               if r.get('software_filtering') is False}
    rows = []
    for channels in (1, 6):
        for rate in (2000, 4000, 8000, 16000, 32000, 48000, 96000):
            for fmt in ('flac', 'wav'):
                measured = [r for r in runs if (r['channels'], r['rate_hz'], r['format']) == (channels, rate, fmt)]
                run = max(measured, key=lambda r: r['requested_seconds']) if measured else {}
                admitted = channels * rate <= 96000
                status = 'Not retested with hardware-only firmware'
                if not admitted:
                    status = 'Outside current startup storage budget'
                if channels == 1 and fmt == 'flac' and rate in decoded:
                    status = '60 s RPC fixture PCM pass; application load unmeasured'
                if run:
                    status = ('10-min screening candidate' if run['requested_seconds'] >= 600 else 'Short screening pass') if run['clean'] else 'Failed recording'
                rows.append(dict(rate_hz=rate, channels=channels, encoding=fmt,
                                 startup_admitted=admitted, assessment=status,
                                 recording_seconds=run.get('requested_seconds', 60 if rate in decoded and channels == 1 and fmt == 'flac' else ''),
                                 cpu_mean_percent=run.get('cpu_mean_percent', ''),
                                 cpu_max_percent=run.get('cpu_max_percent', ''),
                                 buffer_peak_percent=run.get('backlog_max_percent', '')))
    with (root / 'combinations.csv').open('w', newline='', encoding='utf-8') as output:
        writer = csv.DictWriter(output, fieldnames=list(rows[0]))
        writer.writeheader()
        writer.writerows(rows)
    (root / 'combinations.json').write_text(json.dumps(rows, indent=2) + '\n')
    lines = ['# U5 hardware-only audio — 2026-12-03', '',
             'Software FIR decimation, coefficients and software DC blocking have been removed, including their build feature. '
             'Every supported U5 rate (2/4/8/16/32/48/96 kHz) now comes directly from MDF hardware CIC + reshape /4 + HPF. '
             'DMA forwarding only unpacks and interleaves PCM. Startup and RPC share these profiles. '
             'L4 retains direct 16 kHz DFSDM hardware decimation with no software audio filters.', '',
             'The hardware settings and clock-band tradeoffs are documented in the '
             '[Audio ADR](../../../SpecAndDesign/ADR/services/audio/Service%20Audio.md). '
             'At 2/4/8 kHz the microphone uses supported lower clock bands; these profiles are not claimed acoustically equivalent '
             'to the retired software-decimated profiles. No calibrated acoustic qualification was performed.', '',
             '| Rate | Channels | Encoding | Recording s | CPU mean / max % | Peak PCM buffer % | Result |',
             '| --- | ---: | --- | ---: | ---: | ---: | --- |']
    for r in runs:
        lines.append(f"| {r['rate_hz']} Hz | {r['channels']} | MIC1 {r['format'].upper()} + five CRCL channels | "
                     f"{r['requested_seconds']} | {r['cpu_mean_percent']:.1f} / {r['cpu_max_percent']:.1f} | "
                     f"{r['backlog_max_percent']:.2f} | {'Pass' if r['clean'] else 'Failed'} |")
    for r in runs:
        c = r['completion']
        lines += ['', f"`{r['name']}`: {r['rotations']} rotations, {c['closed_files']} closed files, "
                  f"{c['backend_bytes']:,} backend bytes. Errors {c['errors']}, dropped scalars {c['losses']}, "
                  f"capture restarts {c['capture_restarts']}, missing capture frames {c['missing_capture_frames']}, storage flags {c['flags']}. "
                  f"Producer-observed peak: {r['producer_peak_scalars']:,} / 192,000 scalar samples. "
                  f"ELF SHA-256: `{r['elf_sha256']}`."]
    lines += ['', 'The previous 605-second software-FIR run measured 84.6% mean / 85.8% maximum CPU and 11.88% peak buffer use. '
              'See the [historical matrix](../u5-matrix-20261203/README.md). '
              'The new comparison uses the same finite application harness, but microphone filtering/gain and ambient sound differ; '
              'it is not a controlled acoustic A/B test.', '',
              'CPU uses executor-union accounting over ten-second windows entirely inside recording; the mean is weighted by window duration. '
              'The inherited log label cadence_s=60 is not the actual window duration. '
              'Buffer peaks include observations immediately after DMA packet publication. '
              'The harness includes application codecs, storage, logging, radio and sensor work, with explicit synthetic UTC and external-power bypass. '
              'These short tests establish screening evidence, not long-term deployment qualification.', '',
              f"All-rate lossless verification: **{len(decoded)}/7 rates decoded and PCM checksummed**. "
              'See [validation](recordings/validation.json) and [target summary](target-summary.log). '
              'Each mono recording must contain exactly 60 seconds of 24-bit PCM, with zero capture errors; '
              'desktop FFmpeg strict decoding must reproduce the independent capture-reader checksum.', '']
    lines += ['The all-rate RPC fixture checks mono capture, rate changes, FLAC and SD readback; it does not reproduce the full application workload. '
              'The earlier application-level mono 96 kHz capture failures have not been retested or resolved by this check.', '']
    audit = read(root / 'readback.json', {})
    if audit:
        summary = audit['target_summary']
        lines += [f"Six-channel SD readback: **{'passed' if not audit['errors'] else 'issues found'}**, "
                  f"{summary['files']} files / {summary['bytes']:,} bytes. "
                  'Full files were read to EOF and checksummed; FLAC/CRCL headers, END status, frame/byte pairing and backend byte totals were checked. '
                  f"Declared discontinuity closures: {len(audit.get('declared_discontinuity_files', []))}. "
                  'Paired payloads were not fully decoded to PCM. See [readback.json](readback.json).', '']
    restoration = read(root / 'restoration.json', {})
    if restoration:
        lines += [f"Normal GPS firmware restoration: **{'verified' if restoration['verified'] else 'check evidence'}**. "
                  'Existing saved settings and LED/beeper schedule retained, with audio off. '
                  'See [restoration.json](restoration.json) and [capture](evidence/restore.log).', '']
    lines += ['The [28-combination table](combinations.csv) distinguishes configuration admission, measured loading and correctness checks. '
              'U5 startup admits up to 96,000 scalar samples/s. Removing the obsolete FIR budget admits six channels at 2/4 kHz; '
              'six channels above 16 kHz remain blocked. Unmeasured cells do not inherit CPU values from the retired FIR matrix.', '',
              'Both normal board release builds and the RPC fixture build passed. Relevant host checks passed: '
              '9 microphone-profile tests, 27 application/audio-service tests, 31 L4-profile application tests, and 8 harness/readback tests. '
              'The full driver suite retains its previously documented GPS framer failure; unrestricted application integration-test discovery '
              'also fails existing crate-local imports. See [validation.json](validation.json).', '',
              'Build identities: [bench](bench-build.json), [normal U5/L4](production-build.json), [RPC](rpc-build.json). '
              'Recording details: [runs.json](runs.json).', '',
              'Regenerate this summary with:', '', '```powershell',
              f'rtk proxy python scripts/u5_hardware_audio_report.py --directory {root.as_posix()}', '```', '']
    (root / 'README.md').write_text('\n'.join(lines), encoding='utf-8')


if __name__ == '__main__':
    main()
