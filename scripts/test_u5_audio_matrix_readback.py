import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest


class CardReadback(unittest.TestCase):
    def audit(self, reference_size=4096, completion=1):
        reference = bytearray(1024)
        reference[:8] = b'fLaC\x80\0\0\x22'
        reference[18:26] = ((16000 << 44) | (31 << 36) | 100).to_bytes(8, 'big')
        companion = bytearray(1024)
        companion[:8] = b'CRCL\r\n\x1a\n'
        struct.pack_into('<I', companion, 32, 16000)
        tail = bytearray(128)
        tail[-52:-48] = b'CRBK'
        tail[-48] = 3
        struct.pack_into('<QQII', tail, 104, 100, reference_size, 1, completion)
        lines = []
        for path, size, head, end in [('/aud.flac',4096,reference,bytes(128)),('/aud.CRCL',2048,companion,tail)]:
            lines.append(f'MATRIX READBACK FILE path={path} bytes={size} fnv32=12345678')
            for kind, data in [('HEAD',head),('TAIL',end)]:
                lines.append(f'MATRIX READBACK {kind} path={path} bytes=['+', '.join(f'{b:x}' for b in data)+']')
        lines.append('MATRIX READBACK COMPLETE files=2 errors=0 bytes=6144')
        with tempfile.TemporaryDirectory() as folder:
            folder = Path(folder)
            log, output = folder/'readback.log', folder/'readback.json'
            log.write_text('\n'.join(lines), encoding='utf-8')
            result = subprocess.run(['rtk','proxy',sys.executable,str(Path(__file__).with_name('u5_audio_matrix_readback.py')),
                                     '--log',str(log),'--output',str(output)], capture_output=True, text=True)
            return result.returncode, json.loads(output.read_text())

    def test_finalized_pair_has_matching_frame_and_byte_counts(self):
        status, report = self.audit()
        self.assertEqual(status, 0)
        self.assertEqual(report['errors'], [])
        self.assertEqual([r['frames'] for r in report['files']], [100,100])

    def test_reference_size_mismatch_fails(self):
        status, report = self.audit(reference_size=4097)
        self.assertNotEqual(status, 0)
        self.assertTrue(any('reference size mismatch' in error for error in report['errors']))

    def test_declared_discontinuity_is_visible_without_being_format_corruption(self):
        status, report = self.audit(completion=4)
        self.assertEqual(status, 0)
        self.assertEqual(report['declared_discontinuity_files'], ['/aud.CRCL'])


if __name__ == '__main__':
    unittest.main()
