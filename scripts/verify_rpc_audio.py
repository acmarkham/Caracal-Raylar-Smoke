"""Recover the seven SD-card FLAC files from an RPC audio target log and verify them."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import numpy as np

RATES = (2000, 4000, 8000, 16000, 32000, 48000, 96000)

def fnv32(data):
    value = 2166136261
    for byte in data:
        value = ((value ^ byte) * 16777619) & 0xffffffff
    return value

def verify(log, destination, partial=False):
    destination.mkdir(parents=True, exist_ok=True)
    files, recorded, profiles, complete, paths = {}, {}, {}, {}, {}
    all_pass = False
    summary = []
    with log.open(encoding='utf-8', errors='strict') as lines:
        for line in lines:
            if 'RPC AUDIO' in line and 'RPC AUDIO DATA' not in line:
                summary.append(line)
            if 'RPC AUDIO CAPTURE ERROR' in line or 'panicked' in line or '[ERROR]' in line:
                raise AssertionError(f'target error: {line.strip()}')
            if 'RPC AUDIO ALL PASS' in line:
                all_pass = True
            match = re.search(r'RPC AUDIO PROFILE rate=(\d+) capture=(\d+) pdm=(\d+) cic=(\d+) sinc=(\d+) reshape=4 hardware_hpf=true scale=(\d+)', line)
            if match:
                rate, capture, pdm, cic, sinc, scale = map(int, match.groups())
                assert rate in RATES and capture == rate
                assert sinc in (4, 5) and cic <= {4: 76, 5: 32}[sinc]
                assert pdm == rate * cic * 4 and (cic ** sinc - 1).bit_length() + 1 <= 26
                assert any(lo <= pdm <= hi for lo, hi in (
                    (380_000, 640_000), (730_000, 1_020_000), (1_170_000, 1_700_000),
                    (1_900_000, 2_600_000), (2_900_000, 3_400_000)))
                profiles[rate] = dict(capture_rate_hz=capture, pdm_clock_hz=pdm, cic_decimation=cic,
                                      sinc=sinc, reshape_decimation=4, hardware_hpf=True,
                                      software_filtering=False, scale_bits=scale)
            # Keep old retained logs verifiable, labelling their retired DSP path.
            match = re.search(r'RPC AUDIO PROFILE rate=(\d+) capture=(\d+) pdm=(\d+) cic=(\d+) sinc=5 reshape=4 fir=(\d+) scale=(\d+)', line)
            if match:
                rate, capture, pdm, cic, fir, scale = map(int, match.groups())
                assert rate in RATES and capture // fir == rate
                assert pdm == capture * cic * 4 and cic <= 32
                assert 1_900_000 <= pdm <= 2_600_000 or 2_900_000 <= pdm <= 3_400_000
                profiles[rate] = dict(capture_rate_hz=capture, pdm_clock_hz=pdm, cic_decimation=cic,
                                      sinc=5, reshape_decimation=4, fir_decimation=fir, scale_bits=scale,
                                      software_filtering=True)
            match = re.search(r'RPC AUDIO RECORDED rate=(\d+) samples=(\d+) elapsed_ms=(\d+) pcm_fnv32=([0-9a-f]+)', line)
            if match:
                rate, samples, elapsed, checksum = match.groups()
                recorded[int(rate)] = dict(samples=int(samples), elapsed_ms=int(elapsed), pcm_fnv32=checksum)
            match = re.search(r'RPC AUDIO FILE BEGIN rate=(\d+) path=(\S+)', line)
            if match:
                rate = int(match[1]); assert rate not in files
                files[rate] = bytearray(); paths[rate] = match[2]
            match = re.search(r'RPC AUDIO DATA rate=(\d+) offset=(\d+) bytes=\[([^]]*)\]', line)
            if match:
                rate, offset = int(match[1]), int(match[2])
                assert offset == len(files[rate]), f'export gap at {rate} Hz: {offset}'
                files[rate].extend(bytes(int(byte.strip(), 16) for byte in match[3].split(',') if byte.strip()))
            match = re.search(r'RPC AUDIO FILE END rate=(\d+) bytes=(\d+) fnv32=([0-9a-f]+)', line)
            if match:
                rate, length, checksum = match.groups(); rate = int(rate)
                assert len(files[rate]) == int(length)
                assert fnv32(files[rate]) == int(checksum, 16), 'SD readback/export checksum mismatch'
                complete[rate] = checksum
    if not partial:
        assert all_pass, 'missing final target PASS'
        assert set(complete) == set(RATES), f'missing rates: {set(RATES) - set(complete)}'
        assert set(profiles) == set(RATES), 'missing hardware/profile evidence'
    reports = []
    for rate in sorted(complete):
        data = files[rate]
        assert data[:4] == b'fLaC' and data[4] & 0x7f == 0
        packed = int.from_bytes(data[18:26], 'big')
        stream_rate = packed >> 44
        channels = ((packed >> 41) & 7) + 1
        bits = ((packed >> 36) & 31) + 1
        count = packed & ((1 << 36) - 1)
        assert (stream_rate, channels, bits, count) == (rate, 1, 24, rate * 60)
        assert recorded[rate]['samples'] == count
        assert 58500 <= recorded[rate]['elapsed_ms'] <= 61500
        path = destination / f'{rate}Hz.flac'
        path.write_bytes(data)
        probe = json.loads(subprocess.check_output([
            'ffprobe', '-v', 'error', '-show_streams', '-show_format', '-of', 'json', str(path)]))
        stream = probe['streams'][0]
        assert stream['codec_name'] == 'flac' and int(stream['sample_rate']) == rate
        assert int(stream['channels']) == 1 and abs(float(stream['duration']) - 60.0) < 0.00001
        raw = subprocess.run(['ffmpeg', '-v', 'error', '-xerror', '-err_detect', 'explode',
                              '-i', str(path), '-f', 's32le', '-acodec', 'pcm_s32le', '-'],
                             capture_output=True, check=True).stdout
        assert not len(raw) % 4
        pcm = np.frombuffer(raw, dtype='<i4') >> 8  # decoder left-aligns 24-bit PCM in s32le
        assert len(pcm) == count
        checksum = fnv32(pcm.astype('<i4').tobytes())
        assert checksum == int(recorded[rate]['pcm_fnv32'], 16), 'decoded PCM differs from captured source'
        peak = int(np.abs(pcm.astype(np.int64)).max())
        assert 0 < peak < 8388607, 'silent or full-scale-clipped recording'
        report = dict(rate_hz=rate, seconds=60, channels=1, bits_per_sample=24,
                      bytes=len(data), sha256=hashlib.sha256(data).hexdigest(),
                      sd_path=paths[rate], file_fnv32=complete[rate], peak_counts=peak,
                      rms_counts=float(np.sqrt(np.mean(pcm.astype(np.float64) ** 2))),
                      **recorded[rate], **profiles[rate])
        reports.append(report)
        print(f'{rate:6d} Hz: {count:7d} samples, 60 s, {len(data):8d} bytes, PCM exact, PASS', flush=True)
    elf = Path('target/thumbv8m.main-none-eabihf/release/rpc-audio-rates')
    result = dict(log=str(log), complete=len(reports) == 7 and all_pass,
                  timestamp_source='host-provided laboratory time; GNSS not used',
                  elf_sha256=hashlib.sha256(elf.read_bytes()).hexdigest() if elf.exists() else None,
                  filter=('hardware CIC + reshape /4 + HPF' if profiles and all(
                      not p['software_filtering'] for p in profiles.values()) else 'historical software-filtered profiles'),
                  recordings=reports)
    (destination / 'validation.json').write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
    (destination.parent / 'target-summary.log').write_text(''.join(summary), encoding='utf-8')
    return result

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--log', type=Path, required=True)
    parser.add_argument('--output', type=Path, default=Path('docs/audio/rpc-rates/recordings'))
    parser.add_argument('--allow-partial', action='store_true')
    args = parser.parse_args()
    verify(args.log, args.output, args.allow_partial)
