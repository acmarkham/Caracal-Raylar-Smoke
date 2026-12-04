"""Summarize one-minute L4 bench logs without treating silence as valid audio."""
import argparse
import json
from pathlib import Path
import re
import subprocess


def analyze(path):
    text = path.read_text(encoding="utf-8")
    header = re.search(r"L4 HARDWARE AUDIO rate=(\d+) channels=(\d+) pdm=(\d+) sinc=(\d+) fosr=(\d+) iosr=(\d+) right_shift=(\d+) software_filter=false", text)
    if not header:
        return dict(name=path.stem, error="Hardware profile not reached")
    rate, channels, pdm, sinc, fosr, iosr, shift = map(int, header.groups())
    buffering = re.search(r"L4 SD BUFFER bytes_per_stream=(\d+) streams=(\d+) total_buffer_bytes=(\d+) source_capacity_scalars=(\d+)", text)
    sd_final = re.search(r"L4 SD RECORDING writes=(\d+) write_blocks=(\d+) max_write_blocks=(\d+)", text)
    sd_counts = dict(zip(("writes", "write_blocks", "max_write_blocks"), map(int, sd_final.groups()))) if sd_final else None
    first = re.search(r"L4 QUAD first PCM ticks=(\d+)", text)
    start = int(first[1]) / 1e6 if first else None
    samples = []
    for line in text.splitlines():
        if "L4 BENCH CPU " not in line or "recording=true" not in line:
            continue
        stamp = float(re.match(r"(\d+\.\d+)", line)[1])
        item = {key: int(value) for key, value in re.findall(r"(\w+)=(\d+)", line)}
        if start is None or stamp - item["window_ms"] / 1000 < start:
            continue
        item.update(end_seconds=stamp, cpu_percent=100 * item["active_ms"] / item["window_ms"])
        samples.append(item)
    final = re.search(r"L4 BENCH COMPLETE segments=(\d+) dma_errors=(\d+) dma_rejoins=(\d+) dma_silence_frames=(\d+) retention_silence_frames=(\d+)", text)
    counters = dict(zip(("segments", "dma_errors", "dma_rejoins", "dma_silence_frames", "retention_silence_frames"), map(int, final.groups()))) if final else None
    closures = [dict(zip(("index", "frames", "flac_bytes", "crcl_bytes"), map(int, row))) for row in re.findall(r"AARDWOLF L4 closed index=(\d+) frames=(\d+) flac_bytes=(\d+) crcl_bytes=(\d+)", text)]
    total_frames = sum(c["frames"] for c in closures)
    log_final = re.search(r"L4 BENCH LOG FINAL dropped=(\d+) truncated=(\d+) failures=(\d+) queue_depth=(\d+)", text)
    log_stats = dict(zip(("dropped", "truncated", "failures", "queue_depth"), map(int, log_final.groups()))) if log_final else None
    active = sum(s["active_ms"] for s in samples)
    window = sum(s["window_ms"] for s in samples)
    verified = len(re.findall(r"L4 QUAD VERIFY PASS index=", text))
    capture_clean = bool(counters and counters["segments"] == 1 and total_frames == rate * 60 and all(counters[k] == 0 for k in ("dma_errors", "dma_rejoins", "dma_silence_frames", "retention_silence_frames")))
    stages = []
    for stage, calls, cycles, maximum, wall, count in re.findall(r"L4 PROFILE stage=(\w+) calls=(\d+) cycles=(\d+) max_cycles=(\d+) wall_us=(\d+) bytes=(\d+)", text):
        stages.append(dict(stage=stage, calls=int(calls), cycles=int(cycles), max_cycles=int(maximum), wall_us=int(wall), bytes=int(count), percent_of_60s_at_80MHz=int(cycles) / 48_000_000))
    return dict(name=path.stem, rate_hz=rate, channels=channels,
                stream_buffer_bytes=int(buffering[1]) if buffering else 512,
                sd_recording=sd_counts,
                codec="MIC1 FLAC" if channels == 1 else "MIC1 FLAC + three CRCL channels",
                hardware=dict(pdm_hz=pdm, sinc=sinc, fosr=fosr, iosr=iosr, right_shift=shift, software_filters=False),
                seconds_closed=total_frames / rate, closures=closures,
                cpu_mean_percent=100 * active / window if window else None,
                cpu_peak_percent=max((s["cpu_percent"] for s in samples), default=None),
                cpu_window_count=len(samples), cpu_measured_seconds=window / 1000,
                final_counters=counters, logging=log_stats, capture_clean=capture_clean,
                readback_files=verified, firmware_pass="AARDWOLF L4 PASS segments=1" in text,
                clean=capture_clean and verified == (1 if channels == 1 else 2) and "L4 QUAD VERIFY SYSLOG PASS" in text and "AARDWOLF L4 PASS segments=1" in text and not re.search(r"\[ERROR|panicked|FAULT code=", text),
                codec_max_us=max(map(int, re.findall(r"codec_max_us=(\d+)", text)), default=0),
                poll_max_us=max(map(int, re.findall(r"poll_max_us=(\d+)", text)), default=0),
                append_max_us=max(map(int, re.findall(r"append_(?:max_)?us=(\d+)", text)), default=0),
                panic="panicked at" in text, stages=stages, samples=samples)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--snapshot", action="store_true")
    args = parser.parse_args()
    if args.snapshot:
        (args.directory / "source.patch").write_bytes(subprocess.check_output(["rtk", "proxy", "git", "diff"]))
    results = [analyze(path) for path in sorted((args.directory / "evidence").glob("*.log"))]
    (args.directory / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    print(json.dumps([{k: v for k, v in r.items() if k != "samples"} for r in results], indent=2))


if __name__ == "__main__":
    main()
