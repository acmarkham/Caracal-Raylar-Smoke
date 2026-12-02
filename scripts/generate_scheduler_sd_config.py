"""Produce a real config.caracal and its canonical expected schedule bytes."""
from pathlib import Path
import json
import struct
import zlib

slots = [index % 3 for index in range(240)]
states = {}
data = bytearray(struct.pack('<HIBBH', 1, 2026120201, 1, 0, len(slots)))
data.extend((slots[index] << 4) | slots[index+1] for index in range(0, len(slots), 2))
data.append(3)
for index, hz in enumerate((700, 1000, 1400)):
    states[str(index)] = dict(entry_rpc=[f'led.set({index},true)', f'beeper.beep({hz},150)'], exit_rpc=[f'led.set({index},false)'])
    led = lambda enabled: b'\x07led.set\x02\x02' + bytes([index, 1, enabled])
    beep = b'\x0bbeeper.beep\x02\x03' + struct.pack('<I',hz) + b'\x03' + struct.pack('<I',150)
    data.extend(bytes([index,2]) + led(1) + beep + b'\x01' + led(0))
data.extend(struct.pack('<I', zlib.crc32(data)))
config = dict(schema_version=1, audio=dict(enabled=False), schedule=dict(format_version=1, revision=2026120201, enabled=True, repeat='hourly', slots_per_period=len(slots), states=states, slots=slots))
root = Path(__file__).resolve().parents[1] / 'docs/scheduler'
root.mkdir(parents=True, exist_ok=True)
text = json.dumps(config, indent=2) + '\n'
assert len(text.encode()) <= 4096
(root/'sd-config.caracal').write_text(text, encoding='utf-8')
(root/'sd-schedule-v1.bin').write_bytes(data)
print('JSON bytes',(root/'sd-config.caracal').stat().st_size,'canonical schedule bytes',len(data),'revision',config['schedule']['revision'])
