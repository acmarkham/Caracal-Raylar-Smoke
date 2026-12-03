"""Measure real Aardwolf profiles with the explicit bench-u5-matrix image.

The frozen ELF has one unique 32-byte flash parameter record. Patching that
record lets every profile use identical machine code, with no SD provisioning
or deployment-policy changes. Each run closes its recorder before completion.
"""
import argparse
import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import queue
import re
import signal
import struct
import subprocess
import threading
import time

RATES = [2000, 4000, 8000, 16000, 32000, 48000, 96000]
RECORD = struct.pack('<8I', 0x55354D58, 0x42504331, 16000, 1, 0, 125, 0x87654321, 0x10293847)


def stop(process):
    if process.poll() is not None:
        return
    if os.name == 'nt':
        helper = ('import ctypes; k=ctypes.windll.kernel32; k.FreeConsole(); '
                  f'ok=k.AttachConsole({process.pid}); '
                  'k.SetConsoleCtrlHandler(None,True); '
                  f'sent=k.GenerateConsoleCtrlEvent(1,{process.pid}); '
                  'k.FreeConsole(); raise SystemExit(0 if ok and sent else 1)')
        subprocess.run([os.sys.executable, '-c', helper], capture_output=True)
    else:
        process.send_signal(signal.SIGINT)
    try:
        process.wait(timeout=15)
    except subprocess.TimeoutExpired:
        process.terminate()
        process.wait(timeout=10)


def values(line):
    return {k: int(v) for k, v in re.findall(r'(\w+)=(-?\d+)\b', line)}


def parameter_page(image, parameter_offset):
    """Reconstruct the complete 16 KiB erase region from ELF32 LOAD segments."""
    if image[:6] != b'\x7fELF\x01\x01':
        raise ValueError('Expected little-endian ELF32')
    phoff = struct.unpack_from('<I', image, 28)[0]
    stride, count = struct.unpack_from('<HH', image, 42)
    segments = [struct.unpack_from('<8I', image, phoff+i*stride) for i in range(count)]
    owners = [s for s in segments if s[0] == 1 and s[1] <= parameter_offset < s[1]+s[4]]
    if len(owners) != 1:
        raise ValueError('Parameter must belong to exactly one LOAD segment')
    owner = owners[0]
    address = owner[3]+parameter_offset-owner[1]
    page_address = address//16384*16384
    if not 0x08000000 <= page_address < 0x083F8000:
        raise ValueError('Parameter page must be application flash, outside configuration journal')
    page = bytearray(b'\xff'*16384)
    for segment in segments:
        kind, offset, _, physical, length, *_ = segment
        if kind != 1:
            continue
        lo, hi = max(physical, page_address), min(physical+length, page_address+len(page))
        if hi > lo:
            page[lo-page_address:hi-page_address] = image[offset+lo-physical:offset+hi-physical]
    assert page[address-page_address:address-page_address+32] == image[parameter_offset:parameter_offset+32]
    return page_address, page


def summarize(log):
    cpu_windows, timing, progress, life, completion = [], [], [], [], None
    recording_started, recording_stopped = None, None
    admitted, rotations, producer_peak, producer_capacity = None, 0, None, None
    profile_channels = None
    faults = []
    radio, logging = [], []
    for line in log.splitlines():
        stamp = re.search(r'MATRIX SYSLOG \d+ ([\d.]+) INFO', line)
        logged_at = float(stamp[1]) if stamp else None
        if 'audio started utc_us=' in line:
            recording_started = logged_at
        if 'audio stopped losses=' in line:
            recording_stopped = logged_at
        if 'policy_admitted=' in line:
            admitted = 'policy_admitted=true' in line
            profile_channels = values(line).get('channels')
        if 'cpu usage=' in line:
            match = re.search(r'usage=([\d.]+)%', line)
            if match:
                cpu_windows.append((logged_at, float(match[1]), values(line)))
        if 'audio timing codec_max_us=' in line:
            timing.append(values(line))
        if 'audio health encoded_frames=' in line:
            progress.append(values(line))
        if 'audio lifecycle open_max_us=' in line:
            life.append(values(line))
        if 'Radio ' in line and 'summary active=' in line:
            radio.append(values(line))
        if 'summary2 ' in line:
            logging.append(values(line))
        if 'audio rotation rate=' in line:
            rotations += 1
        if 'U5 MATRIX COMPLETE' in line:
            completion = values(line)
        if 'U5 MATRIX BUFFER' in line:
            producer_peak = values(line).get('producer_peak_scalars')
            producer_capacity = values(line).get('capacity_scalars')
        if any(s in line for s in ('panicked', 'HardFault', 'audio write failed', 'audio stalled', 'audio start failed', 'audio discontinuity', 'audio close failed')):
            faults.append(line.strip())
    steady_windows = [w for w in cpu_windows
                      if w[0] is not None
                      and (recording_started is None or w[0] >= recording_started + 10)
                      and (recording_stopped is None or w[0] <= recording_stopped)]
    steady = [w[1] for w in steady_windows]
    window_ms = sum(w[2].get('window_ms', 0) for w in steady_windows)
    active_ms = sum(w[2].get('active_ms', 0) for w in steady_windows)
    maximum = lambda rows, key: max((r.get(key, 0) for r in rows), default=0)
    backlog = max(maximum(timing, 'backlog_max_samples'), maximum(life, 'backlog_after'))
    capacity = maximum(timing, 'source_capacity_samples') or producer_capacity
    if producer_peak is not None:
        backlog = max(backlog, producer_peak)
    rotation_markers = rotations
    if profile_channels is not None:
        files_per_segment = 2 if profile_channels == 6 else 1
        # The cumulative counter is also sampled while recording, and the
        # finite run closes exactly one final (possibly partial) segment.
        closed_during_recording = maximum(progress, 'closed_files')//files_per_segment
        closed_before_final = max(0, (completion or {}).get('closed_files', 0)//files_per_segment-1)
        rotations = max(rotations, closed_during_recording, closed_before_final)
    clean = bool(completion and not faults and rotations >= 1
                 and completion.get('encoded_frames', 0) > 0
                 and completion.get('closed_files', 0) >= 2
                 and all(completion.get(k) == 0 for k in ('errors', 'losses', 'capture_restarts', 'missing_capture_frames', 'flags')))
    return dict(policy_admitted=admitted, completed=completion is not None,
                clean=clean, rotations=rotations, rtt_rotation_markers=rotation_markers, completion=completion,
                cpu_percent_samples=steady, cpu_mean_percent=100*active_ms/window_ms if window_ms else None,
                recording_started_uptime_s=recording_started, recording_stopped_uptime_s=recording_stopped,
                cpu_max_percent=max(steady) if steady else None,
                backlog_max_scalars=backlog, source_capacity_scalars=capacity,
                producer_peak_scalars=producer_peak,
                backlog_max_percent=100*backlog/capacity if capacity else None,
                codec_max_us=maximum(timing, 'codec_max_us') if timing else None,
                write_max_us=maximum(timing, 'write_max_us') if timing else None,
                open_max_us=maximum(life, 'open_max_us'), finish_max_us=maximum(life, 'finish_max_us'),
                radio_last=radio[-1] if radio else None,
                logging_last=logging[-1] if logging else None,
                log_drops_increase=(logging[-1].get('log_drops',0)-logging[0].get('log_drops',0)) if logging else None,
                health=progress, timing=timing, lifecycle=life, faults=faults)


def run(args, base, rate, channels, fmt):
    name = f'{channels}ch-{rate:05d}Hz-{fmt}-{args.seconds}s'
    out = args.output
    result_path = out / (name+'.json')
    if not args.force:
        for candidate in sorted(out.glob(f'{channels}ch-{rate:05d}Hz-{fmt}-*s.json')):
            previous = json.loads(candidate.read_text())
            if previous.get('completed') and previous.get('requested_seconds', 0) >= args.seconds:
                print('RESUME', previous['name'], flush=True)
                return previous
    if result_path.exists() and not args.force:
        previous = json.loads(result_path.read_text())
        if previous.get('completed'):
            print('RESUME', name, flush=True)
            return previous
    image = bytearray(base)
    offset = image.index(RECORD)
    image[offset:offset+32] = struct.pack('<8I', 0x55354D58, 0x42504331, rate, channels,
                                         int(fmt == 'wav'), args.seconds, 0x87654321, 0x10293847)
    frozen = out/(name+'.elf')
    frozen.write_bytes(image)
    setup_commands, setup_output = [], []
    command = ['probe-rs', 'run', '--chip', 'STM32U595VJ', '--probe', args.probe,
               '--speed', str(args.speed), '--verify', '--preverify', '--non-interactive',
               '--no-catch-reset', '--disable-progressbars', '--no-location', str(frozen)]
    if args.fast_profile_switch and getattr(args, '_programmed', False):
        # A full verified image established the baseline in this invocation.
        # Only this complete erase region differs between subsequent images.
        address, page = parameter_page(image, offset)
        page_path = out/(name+'.parameter-page.bin')
        page_path.write_bytes(page)
        common = ['--chip', 'STM32U595VJ', '--probe', args.probe, '--speed', str(args.speed)]
        setup_commands = [
            ['probe-rs', 'download', *common, '--binary-format', 'bin', '--base-address', hex(address),
             '--verify', '--disable-progressbars', str(page_path)],
            ['probe-rs', 'reset', *common],
        ]
        for setup in setup_commands:
            result = subprocess.run(setup, capture_output=True, text=True, timeout=90,
                                    **(dict(creationflags=subprocess.CREATE_NO_WINDOW) if os.name=='nt' else {}))
            setup_output.append(result.stdout+result.stderr)
            if result.returncode:
                raise RuntimeError(f'Parameter programming/reset failed: {result.stdout}{result.stderr}')
        command = ['probe-rs', 'attach', *common, '--non-interactive', '--no-catch-reset', '--no-location', str(frozen)]
    launch = {}
    if os.name == 'nt':
        startup = subprocess.STARTUPINFO()
        startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
        startup.wShowWindow = 0
        launch = dict(creationflags=subprocess.CREATE_NEW_PROCESS_GROUP | subprocess.CREATE_NEW_CONSOLE, startupinfo=startup)
    started = time.monotonic()
    stamp = dt.datetime.now(dt.timezone.utc).isoformat()
    print('START', name, stamp, flush=True)
    process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                               text=True, encoding='utf-8', errors='replace', bufsize=1, **launch)
    messages = queue.Queue()
    def reader():
        for line in process.stdout:
            messages.put(line)
        messages.put(None)
    threading.Thread(target=reader, daemon=True).start()
    lines, done_at, recording_at = [], None, None
    try:
        with (out/(name+'.log')).open('w', encoding='utf-8') as log:
            for output in setup_output:
                log.write(output)
            while time.monotonic()-started < max(420, args.seconds+180):
                try:
                    line = messages.get(timeout=1)
                except queue.Empty:
                    if process.poll() is not None or done_at and time.monotonic()-done_at > 2:
                        break
                    if recording_at and time.monotonic()-recording_at > args.seconds+40:
                        break
                    continue
                if line is None:
                    break
                lines.append(line)
                log.write(line)
                log.flush()
                if any(s in line for s in ('U5 MATRIX', 'cpu usage=', 'audio timing ', 'audio rotation ', 'panicked', 'HardFault', 'audio write failed', 'audio stalled')):
                    print(name, line.rstrip(), flush=True)
                if 'audio started utc_us=' in line:
                    recording_at = time.monotonic()
                if 'U5 MATRIX COMPLETE' in line:
                    done_at = time.monotonic()
                if any(s in line for s in ('panicked', 'HardFault')):
                    break
                if done_at and time.monotonic()-done_at > 2:
                    break
    finally:
        stop(process)
        time.sleep(0.5)  # Allow Windows USB cancellation/handle cleanup before reopening ST-Link.
    result = dict(name=name, started_utc=stamp, rate_hz=rate, channels=channels, format=fmt,
                  requested_seconds=args.seconds, elf_sha256=hashlib.sha256(image).hexdigest(),
                  parameter_file_offset=offset, command=command,
                  setup_commands=setup_commands,
                  elapsed_host_seconds=time.monotonic()-started,
                  **summarize(''.join(lines)))
    result_path.write_text(json.dumps(result, indent=2)+'\n')
    if result['completed']:
        args._programmed = True
    print('RESULT', name, 'CLEAN' if result['clean'] else 'FAILED',
          'cpu', result['cpu_mean_percent'], 'backlog%', result['backlog_max_percent'], flush=True)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--elf', type=Path, required=True)
    parser.add_argument('--output', type=Path, default=Path('docs/audio/u5-matrix-20261203/evidence'))
    parser.add_argument('--seconds', type=int, default=125)
    parser.add_argument('--rates', type=int, nargs='+', choices=RATES, default=RATES)
    parser.add_argument('--channels', type=int, nargs='+', choices=[1,6], default=[1, 6])
    parser.add_argument('--formats', nargs='+', choices=['flac','wav'], default=['flac','wav'])
    parser.add_argument('--case', nargs=3, action='append', metavar=('CHANNELS','RATE','FORMAT'),
                        help='Repeat for selected follow-up cases instead of a Cartesian sweep')
    parser.add_argument('--probe', default='0483:374b:0667FF505277504867014435')
    parser.add_argument('--speed', type=int, default=8000)
    parser.add_argument('--fast-profile-switch', action='store_true',
                        help='Program only the parameter erase region; needs reliable repeated USB reopen/reset support')
    parser.add_argument('--force', action='store_true')
    args = parser.parse_args()
    if args.seconds <= 0:
        parser.error('--seconds must be positive')
    if args.case:
        try:
            cases = [(int(ch), int(rate), fmt) for ch, rate, fmt in args.case]
            assert all(ch in (1,6) and rate in RATES and fmt in ('flac','wav') for ch,rate,fmt in cases)
        except (ValueError, AssertionError):
            parser.error('--case requires supported CHANNELS RATE FORMAT values')
    else:
        cases = [(ch,rate,fmt) for ch in args.channels for rate in args.rates for fmt in args.formats]
    base = args.elf.read_bytes()
    if base.count(RECORD) != 1:
        parser.error('Expected exactly one laboratory parameter record; use a fresh bench-u5-matrix ELF')
    args.output.mkdir(parents=True, exist_ok=True)
    results = []
    for channels, rate, fmt in cases:
        results.append(run(args, base, rate, channels, fmt))
        (args.output/'matrix.json').write_text(json.dumps(results, indent=2)+'\n')
        if (args.output/'pause-after-profile').exists():
            print('Paused at a completed profile boundary', flush=True)
            return
    print('MATRIX FINISHED', len(results), 'profiles;', sum(r['clean'] for r in results), 'clean', flush=True)


if __name__ == '__main__':
    main()
