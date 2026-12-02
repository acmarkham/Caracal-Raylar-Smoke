"""Verify a device's schedule pointer addresses the canonical bytes in its image."""
import argparse
import hashlib
import json
from pathlib import Path
import re

parser = argparse.ArgumentParser()
parser.add_argument('capture', type=Path)
parser.add_argument('manifest', type=Path)
args = parser.parse_args()
capture = json.loads(args.capture.read_text(encoding='utf-8'))
manifest = json.loads(args.manifest.read_text(encoding='utf-8'))
image = next(image for image in manifest['images'] if Path(image['elf']).resolve() == Path(capture['source_elf']).resolve())
assert capture['pass'], 'device cycle did not pass'
assert capture['elf_sha256'] == image['elf_sha256'], 'ELF identity mismatch'
binary = Path(image['bin']).read_bytes()
assert hashlib.sha256(binary).hexdigest() == image['bin_sha256'], 'binary identity mismatch'
log = args.capture.with_suffix('.log').read_text(encoding='utf-8')
match = re.search(r'SCHEDULER flash object address=0x([0-9a-fA-F]+) bytes=(\d+) revision=(\d+)', log)
assert match, 'no flash object diagnostic'
address, length, revision = int(match[1], 16), int(match[2]), int(match[3])
base = 0x0C000000 if 'trustzone-secure' in image['features'] else 0x08000000
capacity = 1024 * 1024 if image['board'] == 'l4' else 4 * 1024 * 1024
assert base <= address and address + length <= base + capacity, 'schedule pointer outside flash'
fixture = Path('apps/aardwolf_common/fixtures/output-schedule-v1.bin').read_bytes()
assert length == len(fixture), 'unexpected schedule length'
assert binary[address - base:address - base + length] == fixture, 'device pointer does not select canonical fixture bytes'
result = dict(result='PASS', board=image['board'], flash_address=f'0x{address:08X}', bytes=length,
              revision=revision, canonical_image_bytes_match=True, elf_sha256=capture['elf_sha256'],
              scheduler_beeps_hz=capture['scheduler_beeps_hz'])
args.capture.with_suffix('.flash-verification.json').write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
print(json.dumps(result, indent=2))
