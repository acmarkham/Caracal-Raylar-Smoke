"""Build the L4 SD helper or reconstruct its bounded, read-only RTT exports."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='command', required=True)
    build = sub.add_parser('build-helper')
    build.add_argument('--config', type=Path)
    build.add_argument('--config-path', default='/caracal.config')
    build.add_argument('--export', action='append', default=[])
    decode = sub.add_parser('extract')
    decode.add_argument('log', type=Path)
    decode.add_argument('output', type=Path)
    args = parser.parse_args()
    if args.command == 'build-helper':
        env = dict(os.environ)
        for key in ('AARDWOLF_SD_CONFIG_JSON', 'AARDWOLF_SD_CONFIG_PATH',
                    'AARDWOLF_SD_INSPECT_ONLY', 'AARDWOLF_SD_EXPORT_PATHS'):
            env.pop(key, None)
        if args.config:
            env.update(AARDWOLF_SD_CONFIG_JSON=args.config.read_text(),
                       AARDWOLF_SD_CONFIG_PATH=args.config_path)
        else:
            env['AARDWOLF_SD_INSPECT_ONLY'] = '1'
        env['AARDWOLF_SD_EXPORT_PATHS'] = ';'.join(args.export)
        subprocess.run(['rtk', 'cargo', 'build', '-p', 'aardwolf', '--bin',
                        'scheduler-sd-l4-helper', '--no-default-features', '--features',
                        'board-l4', '--target', 'thumbv7em-none-eabihf', '--release',
                        '--offline'], env=env, check=True)
        return
    files = {}
    completed = {}
    for line in args.log.read_text().splitlines():
        match = re.search(r'SD EXPORT path=(\S+) offset=(\d+) data=\[([^\]]*)\]', line)
        if match:
            path, offset, data = match.groups()
            buffer = files.setdefault(path, bytearray())
            assert len(buffer) == int(offset), f'RTT gap in {path} at {offset}'
            buffer.extend(bytes.fromhex(data.replace(',', ' ')))
        match = re.search(r'SD EXPORT END path=(\S+) bytes=(\d+)', line)
        if match:
            path, size = match.groups()
            assert len(files[path]) == int(size), f'incomplete export of {path}'
            completed[path] = int(size)
    assert files and files.keys() == completed.keys(), 'missing export completion'
    args.output.mkdir(parents=True, exist_ok=True)
    for path, data in files.items():
        destination = args.output / path.lstrip('/')
        assert destination.resolve().is_relative_to(args.output.resolve())
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(data)
    print(json.dumps(completed, indent=2))


if __name__ == '__main__':
    main()
