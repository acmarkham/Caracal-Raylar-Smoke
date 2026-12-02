"""Generate the immutable format-1 output fixture; Rust tests check equivalence."""
from pathlib import Path
import struct
import zlib

def led(index, enabled):
    return b'\x07led.set\x02\x02' + bytes([index, 1, enabled])

def beep(hz):
    return b'\x0bbeeper.beep\x02\x03' + struct.pack('<I', hz) + b'\x03' + struct.pack('<I', 150)

data = bytearray(struct.pack('<HIBBH', 1, 20261202, 1, 0, 256))
slots = [index % 3 for index in range(256)]
data.extend((slots[index] << 4) | slots[index + 1] for index in range(0, 256, 2))
data.append(3)
for index, hz in enumerate((700, 1000, 1400)):
    data.extend(bytes([index, 2]) + led(index, 1) + beep(hz) + b'\x01' + led(index, 0))
data.extend(struct.pack('<I', zlib.crc32(data)))
destination = Path(__file__).resolve().parents[1] / 'apps/aardwolf_common/fixtures/output-schedule-v1.bin'
destination.parent.mkdir(parents=True, exist_ok=True)
destination.write_bytes(data)
print(f'{destination}: {len(data)} bytes')
