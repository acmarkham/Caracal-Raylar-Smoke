import struct
import unittest

from u5_audio_matrix import parameter_page, summarize


class MatrixMeasurements(unittest.TestCase):
    def test_cpu_excludes_boot_and_stopped_windows_and_peak_includes_producer(self):
        log = '''
1 [INFO] MATRIX SYSLOG 1 1.000 INFO Audio audio started utc_us=1000000
5 [INFO] MATRIX SYSLOG 2 5.000 INFO Cpu cpu usage=90.0% active_ms=9000 window_ms=10000
11 [INFO] MATRIX SYSLOG 3 11.000 INFO Cpu cpu usage=25.0% active_ms=2500 window_ms=10000
21 [INFO] MATRIX SYSLOG 4 21.000 INFO Cpu cpu usage=50.0% active_ms=5000 window_ms=10000
22 [INFO] MATRIX SYSLOG 5 22.000 INFO Audio audio timing codec_max_us=0 backlog_max_samples=100 source_capacity_samples=192000
60 [INFO] audio rotation rate=16000 channels=6 dropped=0
75 [INFO] MATRIX SYSLOG 6 75.000 INFO Audio audio stopped losses=0
76 [INFO] U5 MATRIX BUFFER producer_peak_scalars=19200 capacity_scalars=192000
78 [INFO] U5 MATRIX COMPLETE errors=0 losses=0 capture_restarts=0 missing_capture_frames=0 encoded_frames=1200000 closed_files=4 flags=0
81 [INFO] MATRIX SYSLOG 7 81.000 INFO Cpu cpu usage=1.0% active_ms=100 window_ms=10000
'''
        result = summarize(log)
        self.assertEqual(result['cpu_percent_samples'], [25,50])
        self.assertEqual(result['cpu_mean_percent'], 37.5)
        self.assertEqual(result['backlog_max_percent'], 10)
        self.assertTrue(result['clean'])
        self.assertFalse(summarize(log.replace('losses=0 capture_restarts', 'losses=1 capture_restarts'))['clean'])

    def test_incomplete_completion_is_not_a_pass(self):
        self.assertFalse(summarize('audio rotation rate=16000\nU5 MATRIX COMPLETE errors=0')['clean'])

    def test_early_failure_keeps_producer_peak_without_ten_second_summary(self):
        result = summarize('U5 MATRIX BUFFER producer_peak_scalars=190080 capacity_scalars=192000')
        self.assertEqual(result['backlog_max_percent'], 99)
        self.assertIsNone(result['codec_max_us'])

    def test_successful_file_closes_recover_a_missing_rtt_rotation_marker(self):
        log = '''U5 MATRIX PROFILE rate=48000 channels=1 format=0 seconds=75 policy_admitted=true
U5 MATRIX COMPLETE errors=0 losses=0 capture_restarts=0 missing_capture_frames=0 encoded_frames=3600000 closed_files=2 flags=0'''
        result = summarize(log)
        self.assertTrue(result['clean'])
        self.assertEqual(result['rotations'], 1)
        self.assertEqual(result['rtt_rotation_markers'], 0)

    def test_page_preserves_code_and_initial_data_in_different_load_segments(self):
        image = bytearray(512)
        image[:6] = b'\x7fELF\x01\x01'
        struct.pack_into('<I', image, 28, 52)
        struct.pack_into('<HH', image, 42, 32, 2)
        struct.pack_into('<8I', image, 52, 1, 128, 0x08004000, 0x08004000, 128, 128, 5, 4)
        struct.pack_into('<8I', image, 84, 1, 256, 0x20000000, 0x08004080, 64, 64, 6, 4)
        image[128:256] = bytes(range(128))
        image[256:320] = b'Z'*64
        address, page = parameter_page(image, 144)
        self.assertEqual(address, 0x08004000)
        self.assertEqual(page[:128], bytes(range(128)))
        self.assertEqual(page[128:192], b'Z'*64)
        self.assertEqual(page[192:], b'\xff'*(16384-192))


if __name__ == '__main__':
    unittest.main()
