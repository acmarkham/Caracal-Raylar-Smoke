"""Regression checks for RF experiment data attribution and missing-log handling."""
import json
from pathlib import Path
import tempfile
import unittest

from gnss_rf_report import analyse, parse, read_text, write_report


def fixture():
    lines = ["0.0 INFO RFTEST boot schema=1 ms=0 state_s=20 rate=16000",
             "RFTEST receiver ms=10 generation=M10 baud=38400",
             "RFTEST profile ms=10 verified=true power=full"]
    for mode in (1, 2):
        start = mode * 20000
        lines.append(f"RFTEST state ms={start} cycle=1 mode={mode} duration_ms=20000")
        for second, noise in ((1, 999), (5, 100 * mode), (10, 120 * mode), (19.5, 888)):
            ms = start + int(second * 1000)
            lines.append(f"RFTEST rf ms={ms} cycle=1 mode={mode} block=0 noise={noise} cw=2 ofs_i=-3 ofs_q=4")
        for seq in (1, 2):
            lines.append(f"RFTEST nav ms={start+5000} cycle=1 mode={mode} seq={seq} tow_ms=1234 fix=3 flags=1 sv=8")
        lines.append(f"RFTEST end ms={start+20000} cycle=1 mode={mode} elapsed_ms=20000 sd_blocks=0 audio_frames=0")
    return lines


class ReportTests(unittest.TestCase):
    def test_low_frequency_sweep_retains_exact_clock_and_cadence_ratios(self):
        lines = fixture() + ["RFTEST experiment ms=0 name=audio_low_frequency_sweep",
            "RFTEST trial ms=0 cycle=1 round=1 case=8 name=80m_div24_low requested_hz=3333333 requested_num=80000000 requested_den=24 pdm_hz=3333333 clock_num=80000000 clock_den=24 divider=24 slew=low rate=16026 rate_num=80000000 rate_den=4992 codec_rate=16000 fosr=208 iosr=1 shift=8 mic_mode=outside_spec duty_ok=true"]
        run = analyse(parse("\n".join(lines), "low sweep")[0])
        row = run["summary"][0]
        self.assertAlmostEqual(row["pdm_hz"], 80_000_000 / 24)
        self.assertEqual(row["requested_hz"], row["pdm_hz"])
        self.assertEqual(row["clock_error_ppm"], 0)
        self.assertEqual(row["duty_min_percent"], 50)
        self.assertEqual(row["duty_max_percent"], 50)
        self.assertAlmostEqual(row["rate_hz"], 80_000_000 / 4992)
        self.assertEqual(row["codec_rate"], 16000)
        self.assertTrue(any("outside the microphone" in w for w in run["warnings"]))
        lines[-1] = lines[-1].replace("requested_num=80000000 requested_den=24", "requested_num=4200000 requested_den=1").replace("clock_den=24 divider=24", "clock_den=19 divider=19").replace("duty_ok=true", "duty_ok=false")
        row = analyse(parse("\n".join(lines), "approximate")[0])["summary"][0]
        self.assertAlmostEqual(row["clock_error_ppm"], (80_000_000 / 19 / 4_200_000 - 1) * 1e6)
        self.assertAlmostEqual(row["duty_min_percent"], 900 / 19)
        self.assertFalse(row["duty_ok"])

    def test_matched_cno_keeps_satellite_dropout_separate_from_level_change(self):
        lines = fixture()
        for mode, levels in [(1, {1: 40, 2: 25, 3: 30}), (2, {1: 32, 2: 0, 4: 45})]:
            for sv, cno in levels.items():
                lines.append(f"RFTEST sat ms={mode*20000+5000} cycle=1 mode={mode} seq={mode} tow_ms={mode*1000} gnss=0 sv={sv} cno={cno}")
        # A zero in another epoch must not invent a numeric loss for a tracked SV.
        lines.append("RFTEST sat ms=50000 cycle=1 mode=2 seq=3 tow_ms=3000 gnss=0 sv=1 cno=0")
        quiet, active = analyse(parse("\n".join(lines), "dropout")[0])["summary"]
        self.assertEqual(quiet["matched_delta_cno"], 0)
        self.assertEqual(active["matched_delta_cno"], -8)
        self.assertEqual(active["matched_satellites"], 1)
        self.assertEqual(active["unavailable_reference_sv"], 2)
        self.assertGreater(active["delta_cno"], 0)  # Survivor/population bias in aggregate medians.
        missing = analyse(parse("\n".join(fixture()), "no SAT")[0])["summary"][1]
        self.assertIsNone(missing["matched_delta_cno"])
        self.assertIsNone(missing["unavailable_reference_sv"])

    def test_startup_failure_keeps_raw_registers_and_does_not_complete_the_state(self):
        lines=fixture()+[
            "RFTEST state ms=80000 cycle=5 mode=7 duration_ms=20000",
            "RFTEST sync ms=80001 cycle=5 mode=0 requested_mode=7 ready=false final_isr=0x00ff0000",
            "RFTEST fault ms=80002 cycle=5 mode=7 component=dfsdm_clock filter=0 bank=1 pdm_hz=1600000 slew=low isr=0x00ff4000 clock_faults=0xaa",
            "RFTEST registers ms=80002 cycle=5 isr0=0x00ff4000 ndtr0=128"]
        run=analyse(parse("\n".join(lines),"failure trace")[0])
        self.assertFalse(any(s["cycle"]==5 for s in run["summary"]))
        self.assertTrue(any("component=dfsdm_clock" in w and "isr=0x00ff4000" in w for w in run["warnings"]))
        self.assertTrue(any("synchronization failed" in w for w in run["warnings"]))
        self.assertEqual(next(e for e in run["events"] if e["kind"]=="registers")["isr0"],"0x00ff4000")
    def test_clock_profiles_and_capture_phases_have_separate_quiet_controls(self):
        lines=["RFTEST boot schema=1 ms=0 state_s=20 rate=16000",
               "RFTEST experiment ms=0 name=audio_clock_sweep",
               "RFTEST profile ms=0 verified=true"]
        for cycle,case,pdm,slew in [(1,0,3200000,"very_high"),(2,3,2000000,"medium")]:
            lines.append(f"RFTEST trial ms=0 cycle={cycle} round=1 case={case} name=case_{case} pdm_hz={pdm} divider={80000000//pdm} slew={slew} fosr={pdm//16000} shift=8")
            for index,mode in enumerate([1,6,7,3]):
                start=cycle*100000+index*20000
                lines.append(f"RFTEST state ms={start} cycle={cycle} mode={mode} duration_ms=20000")
                lines.append(f"RFTEST rf ms={start+5000} cycle={cycle} mode={mode} block=0 noise={100*cycle+mode}")
                lines.append(f"RFTEST end ms={start+20000} cycle={cycle} mode={mode} elapsed_ms=20000 sd_blocks=0 audio_frames={320000 if mode in (7,3) else 0}")
        run=analyse(parse("\n".join(lines),"clock sweep")[0])
        rows=run["summary"]
        self.assertEqual(len(rows),8)
        self.assertEqual([r["case"] for r in rows],[0]*4+[3]*4)
        self.assertEqual(rows[1]["delta_noise"],5)
        self.assertEqual(rows[5]["delta_noise"],5)
        self.assertEqual(rows[4]["pdm_hz"],2000000)
        self.assertEqual(rows[4]["slew"],"medium")
        self.assertFalse(any("Unexpected" in w or "No audio" in w for w in run["warnings"]))
        self.assertTrue(all(e["case"] in (0,3) for e in run["samples"]))

    def test_missing_sweep_metadata_stays_unknown(self):
        lines=fixture()+["RFTEST experiment ms=0 name=audio_clock_sweep"]
        run=analyse(parse("\n".join(lines),"damaged sweep")[0])
        self.assertEqual(run["summary"][0]["case"],-1)
        self.assertIsNone(run["summary"][0]["pdm_hz"])
        self.assertTrue(any("Missing clock profile" in w for w in run["warnings"]))
    def test_settling_tail_epoch_dedup_and_paired_baseline(self):
        run = analyse(parse("\n".join(fixture()), "fixture")[0])
        a, b = run["summary"]
        self.assertEqual(a["noise"], 110)
        self.assertEqual(b["noise"], 220)
        self.assertEqual(b["delta_noise"], 110)
        self.assertEqual(a["nav_n"], 1)
        self.assertEqual(a["fix_percent"], 100)
        self.assertIsNone(a["pga"])

    def test_spectra_are_atomic_and_never_filled_with_zeros(self):
        lines = fixture()
        for seq, chunks in ((1, 4), (2, 3)):
            lines.append(f"RFTEST span ms=25000 cycle=1 mode=1 seq={seq} block=0 pga=13 center_hz=1579500000 span_hz=32000000 res_hz=125000")
            for offset in range(chunks):
                lines.append(f"RFTEST bins ms=25000 cycle=1 mode=1 seq={seq} block=0 offset={offset*64} hex=" + "09" * 64)
        run = analyse(parse("\n".join(lines), "fixture")[0])
        self.assertEqual(len(run["spectra"]), 1)
        self.assertEqual(run["spectra"][0]["bins"], [9] * 256)
        self.assertTrue(any("Incomplete/corrupt" in w for w in run["warnings"]))

    def test_boots_incomplete_states_and_errors_remain_visible(self):
        text = "\n".join(fixture() + ["RFTEST health ms=60000 uart_errors=2 frame_errors=1",
            "RFTEST boot schema=1 ms=0", "RFTEST state ms=100 cycle=1 mode=5 duration_ms=20000"])
        sessions = parse(text, "fixture")
        self.assertEqual(len(sessions), 2)
        first, second = [analyse(s) for s in sessions]
        self.assertTrue(any("uart_errors" in w for w in first["warnings"]))
        self.assertEqual(second["summary"], [])
        self.assertFalse(second["states"][0]["complete"])

    def test_m8_iq_no_spectrum_and_zero_fix(self):
        m8 = [line.replace("RFTEST rf ", "RFTEST hw ").replace(" ofs_i=-3 ofs_q=4", "") for line in fixture()]
        text = "\n".join(m8 + [
            "RFTEST hw2 ms=25000 cycle=1 mode=1 block=0 ofs_i=-128 mag_i=255 ofs_q=127 mag_q=12",
            "RFTEST capability ms=26000 name=MON_SPAN status=nak count=0",
            "RFTEST nav ms=30000 cycle=1 mode=1 tow_ms=2234 fix=0 flags=0 sv=0"])
        run = analyse(parse(text, "M8")[0])
        self.assertEqual(run["summary"][0]["ofs_i"], -128)
        self.assertEqual(run["summary"][0]["fix_percent"], 50)
        self.assertIsNone(run["summary"][0]["pga"])
        self.assertTrue(any("MON_SPAN" in w for w in run["warnings"]))

    def test_utf16_and_html_safe_json_artifacts(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "log.txt"
            path.write_text("\n".join(fixture()), encoding="utf-16")
            run = analyse(parse(read_text(path), "</script><script>alert(1)</script>")[0])
            out = Path(tmp) / "report.html"
            write_report([run], out, 3, 1)
            self.assertNotIn("</script><script>alert(1)", out.read_text(encoding="utf-8"))
            self.assertEqual(json.loads(out.with_suffix(".json").read_text())["schema"], 1)
            self.assertTrue(out.with_suffix(".csv").read_text().startswith("label,cycle,mode,block"))

    def test_truncated_navigation_is_missing_instead_of_a_false_lost_fix(self):
        lines = fixture() + ["RFTEST nav ms=30000 cycle=1 mode=1 tow_ms=5678 fix="]
        run = analyse(parse("\n".join(lines), "fixture")[0])
        self.assertEqual(run["summary"][0]["fix_percent"], 100)
        self.assertTrue(any("Truncated/invalid nav" in w for w in run["warnings"]))


if __name__ == "__main__":
    unittest.main()
