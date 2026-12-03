"""Verify the real-GPS minute schedule, journal, GPIO trace and SD FLAC exports."""
import argparse
import array
import hashlib
import json
from pathlib import Path
import re
import struct
import subprocess
import zlib


def canonical(config):
    schedule = config['schedule']
    slots = schedule['slots']
    data = bytearray(struct.pack('<HIBBH', 1, schedule['revision'], 1, 0, len(slots)))
    data.extend((slots[i] << 4) | slots[i+1] for i in range(0, len(slots), 2))
    data.append(len(schedule['states']))
    for state, definition in sorted(schedule['states'].items(), key=lambda item: int(item[0])):
        data.append(int(state))
        for phase in ('entry_rpc', 'exit_rpc'):
            calls = definition.get(phase, [])
            data.append(len(calls))
            for call in calls:
                match = re.fullmatch(r'(audio.set_enabled|led.set)\((?:(\d+),)?(true|false)\)', call)
                assert match, f'unsupported test-fixture call: {call}'
                name, led, enabled = match.groups()
                data.extend(bytes([len(name)]) + name.encode())
                data.append(1 if led is None else 2)
                if led is not None:
                    data.extend((2, int(led)))  # RPC u8
                data.extend((1, int(enabled == 'true')))  # RPC bool
    data.extend(struct.pack('<I', zlib.crc32(data)))
    return bytes(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('capture', type=Path)
    parser.add_argument('manifest', type=Path)
    parser.add_argument('--config', type=Path, default=Path('docs/scheduler/l4-minute/config.caracal'))
    parser.add_argument('--journal', type=Path)
    parser.add_argument('--exports', type=Path)
    parser.add_argument('--flac', type=Path, default=Path('target/flac-tools/flac-1.5.0-win/Win64/flac.exe'))
    args = parser.parse_args()
    config = json.loads(args.config.read_text())
    expected = canonical(config)
    capture = json.loads(args.capture.read_text())
    image = next(i for i in json.loads(args.manifest.read_text())['images'] if i['board'] == 'l4')
    assert capture['pass'] and capture['sd_selected']
    assert capture['elf_sha256'] == image['elf_sha256']
    assert hashlib.sha256(args.capture.with_suffix('.elf').read_bytes()).hexdigest() == image['elf_sha256']
    assert not image['local_time']
    assert not set(image['features']) & {'local-time', 'scheduler-sd-test', 'scheduler-test-clock'}
    assert expected not in Path(image['bin']).read_bytes(), 'schedule must come from SD/flash'
    obj = capture['flash_object']
    assert obj['revision'] == config['schedule']['revision'] and obj['bytes'] == len(expected)
    log = args.capture.with_suffix('.log').read_text()
    assert 'source=GpsPps' in log and 'channels=1 enabled=false format="Flac"' in log
    assert not any(s in log for s in ('HardFault', 'panicked at', 'AARDWOLF L4 FAULT', 'RpcFault', 'result: Hard', 'guard=bad', 'Discontinuity'))
    assert 'log_dropped=0 log_truncated=0 log_errors=0' in log
    transitions = [dict(utc=int(m[1]), us=int(m[2]), slot=int(m[3]), state=int(m[4]))
                   for m in re.finditer(r'Transition \{ utc: UtcTimestamp \{ seconds: (\d+), microseconds: (\d+) \}, slot: (\d+), previous: .*?, next: (\d+), result: Complete', log)]
    assert len(transitions) >= 5
    for transition in transitions:
        assert transition['state'] == int(transition['slot'] % 2 == 0)
    for previous, current in zip(transitions[1:], transitions[2:]):
        assert current['utc'] - previous['utc'] == 60
        assert current['utc'] % 60 == 0 and current['us'] < 20_000
    blue = [(float(m[1]), m[2] == 'true') for m in re.finditer(r'([\d.]+) \[INFO \] L4 BLUE led_on=(true|false)', log)]
    # Initial acquisition may enter halfway through an enabled minute.
    steady_blue = [(after[0] - before[0], before[1]) for before, after in zip(blue[2:], blue[3:])]
    assert len(steady_blue) >= 3 and all(abs(duration - 60) < .025 for duration, _ in steady_blue)
    starts = {int(m[1]): int(m[2]) for m in re.finditer(r'begin index=(\d+) utc=(\d+) stream=flac', log)}
    closed = [dict(index=int(m[1]), frames=int(m[2]), bytes=int(m[3]), crcl_bytes=int(m[4])) for m in
              re.finditer(r'AARDWOLF L4 closed index=(\d+) frames=(\d+) flac_bytes=(\d+) crcl_bytes=(\d+)', log)]
    full = []
    for recording in closed:
        recording['utc'] = starts[recording['index']]
        recording['seconds'] = recording['frames'] / 16_000
        recording['path'] = f"/{recording['utc'] // 3600 * 3600}/aud_{recording['utc']}.flac"
        assert recording['crcl_bytes'] == 0
        if recording['utc'] % 120 == 0:
            assert 59.95 <= recording['seconds'] <= 60.03, recording
            full.append(recording)
    assert len(full) >= 2
    assert all(b['utc'] - a['utc'] == 120 for a, b in zip(full, full[1:]))
    result = dict(result='PASS', revision=obj['revision'], checksum_crc32=f'0x{zlib.crc32(expected[:-4]):08X}',
                  gps='real PPS', source_elf_sha256=image['elf_sha256'], transitions=transitions,
                  blue_intervals_seconds=[round(d, 6) for d, _ in steady_blue], recordings=closed)
    if args.journal:
        raw = args.journal.read_bytes()
        offset = (obj['address'] - 0x080FF000) // 2048 * 2048
        record = raw[offset:offset+1024]
        assert record[:8] == b'CRLCFG01' and record[-16:] == b'CaracalCommitted'
        crc = bytearray(record[:1008]); crc[20:24] = bytes(4)
        assert zlib.crc32(crc) == struct.unpack_from('<I', record, 20)[0]
        length = struct.unpack_from('<H', record, 10)[0]
        payload = record[32:32+length]
        position = payload.index(b'SCH1') + 6
        assert payload[position:] == expected
        assert obj['address'] == 0x080FF000 + offset + 32 + position
        result['journal'] = dict(crc_valid=True, schedule_matches_config=True,
                                 generation=struct.unpack_from('<Q', record, 12)[0])
    if args.exports:
        assert (args.exports / 'config.caracal').read_bytes() == args.config.read_bytes()
        syslog = (args.exports / 'syslog.txt').read_bytes()
        startup = re.search(r'old_syslog_bytes=(\d+)', log)
        assert startup
        persisted = syslog[int(startup[1]):].decode('utf-8')
        assert f"revision={config['schedule']['revision']}" in persisted
        assert 'result=Complete' in persisted and 'audio disabled by RPC; recording closed' in persisted
        assert not any(s in persisted for s in ('severity=Soft', 'severity=Hard', 'audio_gap ', 'SD rejected', 'flash rejected'))
        for recording in closed:
            assert f"segment_closed index={recording['index']} frames={recording['frames']} " in persisted
        result['persisted_syslog_matches'] = True
        decoded = []
        for recording in full:
            path = args.exports / recording['path'].lstrip('/')
            assert path.stat().st_size == recording['bytes']
            header = path.read_bytes()[:42]
            assert header[:4] == b'fLaC'
            properties = int.from_bytes(header[18:26], 'big')
            assert properties >> 44 == 16_000 and (properties >> 41) & 7 == 0
            assert (properties >> 36) & 31 == 31
            assert properties & ((1 << 36) - 1) == recording['frames']
            pcm = path.with_suffix('.pcm')
            command = [str(args.flac), '-d', '-f', '--silent', '--force-raw-format',
                       '--endian=little', '--sign=signed', f'--output-name={pcm}', str(path)]
            subprocess.run(command, check=True, capture_output=True)
            samples = array.array('i'); samples.frombytes(pcm.read_bytes())
            assert len(samples) == recording['frames'] and max(samples) > min(samples)
            decoded.append(dict(path=recording['path'], frames=len(samples), minimum=min(samples),
                                maximum=max(samples), sha256=hashlib.sha256(path.read_bytes()).hexdigest()))
        result['decoded_flac'] = decoded
    destination = args.capture.with_suffix('.verification.json')
    destination.write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    main()
