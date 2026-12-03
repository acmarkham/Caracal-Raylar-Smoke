"""Validate the executed SD schedule against a raw committed journal readback."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import struct
import zlib

parser = argparse.ArgumentParser()
parser.add_argument('capture', type=Path)
parser.add_argument('record', type=Path)
parser.add_argument('manifest', type=Path)
args = parser.parse_args()
capture = json.loads(args.capture.read_text())
manifest = json.loads(args.manifest.read_text())
image = next(item for item in manifest['images'] if Path(item['elf']).resolve() == Path(capture['source_elf']).resolve())
assert image['elf_sha256'] == capture['elf_sha256']
assert set(image['features']) & {'scheduler-sd-test','bench-sd-detect-bypass'}
assert 'scheduler-test-clock' not in image['features']
expected = Path('docs/scheduler/sd-schedule-v1.bin').read_bytes()
config = json.loads(Path('docs/scheduler/sd-config.caracal').read_text())
binary = Path(image['bin']).read_bytes()
assert hashlib.sha256(binary).hexdigest() == image['bin_sha256']
assert expected not in binary, 'execution image unexpectedly embeds the SD schedule'
assert capture['pass'] and capture['sd_selected']
obj = capture['flash_object']
assert obj['revision'] == config['schedule']['revision']
assert obj['bytes'] == len(expected)
journal_start,journal_end,slot_bytes = (0x080FF000,0x08100000,2048) if image['board']=='l4' else (0x083FC000,0x08400000,8192)
assert journal_start <= obj['address'] < journal_end
base = journal_start + ((obj['address'] - journal_start) // slot_bytes) * slot_bytes
record = args.record.read_bytes()
assert len(record) == 1024 and record[:8] == b'CRLCFG01' and record[-16:] == b'CaracalCommitted'
assert struct.unpack_from('<H', record, 8)[0] == 1
length = struct.unpack_from('<H', record, 10)[0]
generation = struct.unpack_from('<Q', record, 12)[0]
assert length <= 976 and generation > 0
crc_body = bytearray(record[:1008])
crc_body[20:24] = b'\0' * 4
assert zlib.crc32(crc_body) == struct.unpack_from('<I', record, 20)[0], 'journal CRC mismatch'
payload = record[32:32 + length]
pos = 1
settings = {}
for _ in range(payload[0]):
    size = payload[pos]; pos += 1
    key = payload[pos:pos+size].decode(); pos += size
    tag = payload[pos]; pos += 1
    if tag in (1,2): value=payload[pos]; pos+=1
    elif tag == 3: value=struct.unpack_from('<I',payload,pos)[0]; pos+=4
    elif tag == 4: value=struct.unpack_from('<Q',payload,pos)[0]; pos+=8
    elif tag == 5:
        size=payload[pos]; pos+=1+size
        value=struct.unpack_from('<I',payload,pos)[0]; pos+=4
    else: raise AssertionError(f'unknown setting tag {tag}')
    settings[key]=value
assert settings['audio.enabled'] == 0
assert payload[pos:pos+4] == b'SCH1'; pos+=4
size=struct.unpack_from('<H',payload,pos)[0]; pos+=2
assert pos+size == len(payload)
assert payload[pos:] == expected
assert obj['address'] == base+32+pos, 'runtime pointer does not address the selected record schedule'
assert zlib.crc32(expected[:-4]) == struct.unpack_from('<I',expected,len(expected)-4)[0]
log=args.capture.with_suffix('.log').read_text()
selection=re.search(r'persistence="(Committed|Unchanged) \{ generation: (\d+) \}"',log)
assert selection and int(selection[2]) == generation
result=dict(result='PASS', source='SD config.caracal', revision=obj['revision'], generation=generation,
            persistence=selection[1], flash_slot=f'0x{base:08X}', schedule_address=f"0x{obj['address']:08X}",
            canonical_bytes=len(expected), checksum_crc32=f'0x{zlib.crc32(expected[:-4]):08X}',
            journal_crc_valid=True, schedule_matches_sd_config=True, runtime_pointer_matches_record=True,
            execution_image_embeds_schedule=False, beeps_hz=capture['scheduler_beeps_hz'], settings=settings)
args.capture.with_suffix('.verification.json').write_text(json.dumps(result,indent=2)+'\n')
print(json.dumps(result,indent=2))
