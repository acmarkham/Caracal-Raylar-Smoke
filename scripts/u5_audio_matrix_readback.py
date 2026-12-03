"""Validate whole-file SD reads, container sizes and paired CRCL END totals."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--log', type=Path)
    parser.add_argument('--build', action='store_true', help='Build a frozen readback image from the current path manifest')
    parser.add_argument('--paths', type=Path, default=Path('docs/audio/u5-matrix-20261203/readback-paths.txt'))
    parser.add_argument('--runs', type=Path, help='Compare every run against closed-file and backend byte counters')
    parser.add_argument('--output', type=Path, default=Path('docs/audio/u5-matrix-20261203/readback.json'))
    args = parser.parse_args()
    if args.build:
        paths = args.paths.read_text(encoding='utf-8')
        if not paths.strip():
            parser.error('Readback path manifest is empty')
        command = ['rtk','proxy','cargo','build','-p','service-test-config','--bin','audio-matrix-readback','--release','--locked','--offline']
        subprocess.run(command, env=dict(os.environ, U5_MATRIX_PATHS=paths), check=True)
        artifact = Path('target/thumbv8m.main-none-eabihf/release/audio-matrix-readback')
        frozen = args.output.parent/'evidence'/'readback.elf'
        shutil.copyfile(artifact, frozen)
        record = dict(elf=str(frozen), elf_sha256=hashlib.sha256(frozen.read_bytes()).hexdigest(),
                      command=command, paths=paths.splitlines())
        (args.output.parent/'readback-build.json').write_text(json.dumps(record, indent=2)+'\n', encoding='utf-8')
        print('Readback image ready:', frozen, len(record['paths']), 'files')
        return
    if not args.log:
        parser.error('--log is required unless --build is selected')
    files = {}
    complete = None
    for line in args.log.read_text(encoding='utf-8').splitlines():
        match = re.search(r'MATRIX READBACK FILE path=(\S+) bytes=(\d+) fnv32=([0-9a-f]+)', line)
        if match:
            path, size, checksum = match.groups()
            files.setdefault(path, {}).update(path=path, bytes=int(size), fnv32=checksum)
        match = re.search(r'MATRIX READBACK (HEAD|TAIL) path=(\S+) bytes=\[([^]]*)\]', line)
        if match:
            kind, path, data = match.groups()
            files.setdefault(path, {})[kind.lower()] = bytes(int(token.strip(),16) for token in data.split(',') if token.strip())
        match = re.search(r'MATRIX READBACK COMPLETE files=(\d+) errors=(\d+) bytes=(\d+)', line)
        if match:
            complete = dict(zip(['files','errors','bytes'], map(int, match.groups())))
    errors = []
    for path, item in files.items():
        head, tail = item.get('head', b''), item.get('tail', b'')
        problems = []
        try:
            if path.endswith('.flac'):
                assert head[:4] == b'fLaC' and head[4] & 127 == 0, 'FLAC STREAMINFO missing'
                packed = int.from_bytes(head[18:26], 'big')
                item.update(rate_hz=packed >> 44, channels=((packed >> 41) & 7)+1,
                            bits=((packed >> 36) & 31)+1, frames=packed & ((1 << 36)-1))
                assert item['channels'] == 1 and item['frames'] > 0, 'FLAC frame count/channels'
            elif path.endswith('.wav'):
                assert head[:4] == b'RIFF' and head[8:12] == b'WAVE', 'WAV header missing'
                assert struct.unpack_from('<I', head, 4)[0]+8 == item['bytes'], 'RIFF size mismatch'
                paired = path[:-4]+'.CRCL' in files
                header_bytes = 1024 if paired else 512
                assert head[header_bytes-8:header_bytes-4] == b'data', 'WAV data chunk missing'
                assert struct.unpack_from('<I', head, header_bytes-4)[0]+header_bytes == item['bytes'], 'WAV data size mismatch'
                channels = struct.unpack_from('<H', head, 22)[0]
                bits = struct.unpack_from('<H', head, 34)[0]
                frame_bytes = channels*bits//8
                assert (item['bytes']-header_bytes) % frame_bytes == 0, 'WAV incomplete PCM frame'
                item.update(rate_hz=struct.unpack_from('<I', head, 24)[0], channels=channels,
                            bits=bits, frames=(item['bytes']-header_bytes)//frame_bytes)
            elif path.endswith('.CRCL'):
                assert head[:4] == b'CRCL', 'CRCL header missing'
                assert tail[-52:-48] == b'CRBK' and tail[-48] == 3, 'CRCL END missing'
                frames, reference_bytes, blocks, status = struct.unpack_from('<QQII', tail, len(tail)-24)
                item.update(rate_hz=struct.unpack_from('<I', head, 32)[0], frames=frames,
                            reference_bytes=reference_bytes, blocks=blocks, end_status=status,
                            first_source_frame=struct.unpack_from('<Q', head, 44)[0])
                assert status in (1, 2, 4), f'Unknown CRCL END status {status}'
                item['completion_status_name'] = {1:'Boundary', 2:'EarlyStop', 4:'Discontinuity'}[status]
                reference = files.get(path[:-5]+'.flac') or files.get(path[:-5]+'.wav')
                assert reference and reference['bytes'] == reference_bytes, 'CRCL reference size mismatch'
        except (AssertionError, ValueError, IndexError, struct.error) as error:
            problems.append(str(error))
        item['errors'] = problems
        errors.extend(f'{path}: {problem}' for problem in problems)
    # References have now been parsed irrespective of directory order.
    for path, item in files.items():
        if path.endswith('.CRCL'):
            reference = files.get(path[:-5]+'.flac') or files.get(path[:-5]+'.wav')
            if reference and item.get('frames') != reference.get('frames'):
                errors.append(f'{path}: reference/companion frame mismatch')
    if not files or not complete or complete['errors'] or complete['files'] != len(files):
        errors.append('Incomplete readback or target read error')
    if complete and complete['bytes'] != sum(f.get('bytes',0) for f in files.values()):
        errors.append('Target aggregate byte count mismatch')
    comparisons = []
    if args.runs:
        for run in json.loads(args.runs.read_text(encoding='utf-8')):
            paths = run.get('sd_paths', [])
            missing = [p for p in paths if p not in files]
            actual = sum(files[p]['bytes'] for p in paths if p in files)
            expected = (run.get('completion') or {}).get('backend_bytes')
            ok = bool(paths) and not missing and actual == expected
            comparisons.append(dict(run=run['name'], files=len(paths), missing=missing,
                                    backend_bytes=expected, readback_bytes=actual, match=ok))
            if not ok:
                errors.append(f"{run['name']}: closed-file readback/backend byte totals differ or files are missing")
    discontinuities = [p for p, f in files.items() if f.get('end_status') == 4]
    result = dict(target_summary=complete, files=[{k: v for k, v in f.items() if k not in ('head','tail')} for f in files.values()],
                  declared_discontinuity_files=discontinuities, run_comparisons=comparisons, errors=errors)
    args.output.write_text(json.dumps(result, indent=2)+'\n', encoding='utf-8')
    print(json.dumps(dict(target_summary=complete, declared_discontinuities=len(discontinuities), host_errors=errors), indent=2))
    raise SystemExit(bool(errors))


if __name__ == '__main__':
    main()
