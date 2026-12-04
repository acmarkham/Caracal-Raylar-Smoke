"""Summarize the direct-DFSDM L4 32 kHz qualification log."""
import argparse
import json
from pathlib import Path
import re
import subprocess


def summarize(log):
    text = log.read_text(encoding="utf-8")
    first = re.search(r"L4 QUAD first PCM ticks=(\d+)", text)
    assert first, "no captured PCM"
    assert "L4 HARDWARE AUDIO rate=32000 channels=4 pdm=3200000 sinc=4 fosr=100 iosr=1 right_shift=4 software_filter=false" in text
    assert len(re.findall(r"L4 QUAD filter=\d channel=\d cr1=[0-9a-f]+ fcr=80630000", text)) == 4
    first_seconds = int(first[1]) / 1_000_000
    fields = ("active_ms", "idle_ms", "window_ms", "published_frames", "closed",
              "dma_rejoins", "dma_silence_frames", "retention_silence_frames")
    samples = []
    for line in text.splitlines():
        if "L4 BENCH CPU " not in line or "recording=true" not in line:
            continue
        stamp = re.match(r"(\d+\.\d+) ", line)
        assert stamp, line
        values = {key: int(re.search(rf"\b{key}=(\d+)", line)[1]) for key in fields}
        values["end_seconds"] = float(stamp[1])
        # Exclude the first window when it includes preparation/startup.
        if values["end_seconds"] - values["window_ms"] / 1000 < first_seconds:
            continue
        values["cpu_percent"] = 100 * values["active_ms"] / values["window_ms"]
        samples.append(values)
    assert samples, "no complete recording CPU windows"
    closures = [dict(zip(("index", "frames", "flac_bytes", "crcl_bytes"), map(int, match)))
                for match in re.findall(r"AARDWOLF L4 closed index=(\d+) frames=(\d+) flac_bytes=(\d+) crcl_bytes=(\d+)", text)]
    verified = re.findall(r"L4 QUAD VERIFY PASS index=(\d+) stream=(\w+) bytes=(\d+) frames=(\d+) hash=([0-9a-f]+)", text)
    active = sum(s["active_ms"] for s in samples)
    window = sum(s["window_ms"] for s in samples)
    final = re.search(r"L4 BENCH COMPLETE segments=(\d+) dma_errors=(\d+) dma_rejoins=(\d+) dma_silence_frames=(\d+) retention_silence_frames=(\d+)", text)
    counters = dict(zip(("segments", "dma_errors", "dma_rejoins", "dma_silence_frames", "retention_silence_frames"), map(int, final.groups()))) if final else None
    clean = ("AARDWOLF L4 PASS segments=5 dma_errors=0" in text
             and "L4 BENCH COMPLETE segments=5 dma_errors=0 dma_rejoins=0 dma_silence_frames=0 retention_silence_frames=0" in text
             and len(closures) == 5 and all(c["frames"] == 1_920_000 for c in closures)
             and len(verified) == 10 and "L4 QUAD VERIFY SYSLOG PASS" in text
             and all(not s[k] for s in samples for k in
                     ("dma_rejoins", "dma_silence_frames", "retention_silence_frames"))
             and not re.search(r"\[ERROR|panicked|FAULT code=|L4 QUAD DMA read result", text))
    return dict(clean=clean, supported_without_capture_loss=clean,
                firmware_bench_completed="AARDWOLF L4 PASS segments=5" in text,
                assessment="Supported in this bench" if clean else "Failed real-time qualification",
                sample_rate_hz=32000, channels=4,
                encoding="MIC1 FLAC + three CRCL v2 channels", fake_gps=True,
                hardware=dict(pdm_clock_hz=3200000, sinc_order=4, fosr=100,
                              iosr=1, right_shift=4, software_filter=False),
                requested_recording_seconds=300,
                completed_recording_seconds=sum(c["frames"] for c in closures) / 32000,
                final_counters=counters, cpu_window="approximately one second",
                shutdown_logging_assertion="panicked at 'assertion failed: stats.dropped_messages" in text,
                fixture_exported="L4 QUAD FIXTURE kind=" in text,
                codec_max_us=max(map(int, re.findall(r"codec_max_us=(\d+)", text)), default=0),
                append_max_us=max(map(int, re.findall(r"append_us=(\d+)", text)), default=0),
                codec_frame_budget_us=256 * 1_000_000 // 32000,
                source_capacity_scalars=5120, source_retention_ms=40,
                retention_silence_percent=100 * counters["retention_silence_frames"] / sum(c["frames"] for c in closures) if counters and closures else None,
                cpu_sample_count=len(samples), measured_seconds=window / 1000,
                cpu_window_ms_min=min(s["window_ms"] for s in samples),
                cpu_window_ms_max=max(s["window_ms"] for s in samples),
                cpu_mean_percent=100 * active / window,
                cpu_peak_percent=max(s["cpu_percent"] for s in samples),
                cpu_basis="union of thread and capture executor active intervals; bare IRQ overhead is excluded",
                recording_start_seconds=first_seconds,
                segments=closures, whole_file_readback_count=len(verified), samples=samples)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--snapshot", action="store_true")
    args = parser.parse_args()
    if args.snapshot:
        (args.directory / "source.patch").write_bytes(
            subprocess.check_output(["rtk", "proxy", "git", "diff"]))
    log = args.directory / "evidence/l4-32k-4ch-flac-crcl-sd-bypass.log"
    result = summarize(log)
    (args.directory / "results.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps({k: v for k, v in result.items() if k != "samples"}, indent=2))
    raise SystemExit(0 if result["clean"] else 1)


if __name__ == "__main__":
    main()
