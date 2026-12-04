"""Build, freeze and measure one L4 SD-buffer experiment using the minute bench."""
import argparse
import json
from pathlib import Path
import re
import subprocess

from l4_minute_report import analyze


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("name")
    p.add_argument("--buffer", type=int, choices=(512, 2048, 4096), required=True)
    p.add_argument("--rate", type=int, choices=(16000, 32000), required=True)
    p.add_argument("--channels", type=int, choices=(1, 4), required=True)
    p.add_argument("--profile", action="store_true")
    p.add_argument("--manifest", type=Path, help="Use this exact prebuilt image")
    p.add_argument("--directory", type=Path, default=Path("docs/audio/l4-buffers-20261204"))
    args = p.parse_args()
    out = args.directory
    out.mkdir(parents=True, exist_ok=True)
    features = ["bench-l4-minute"]
    if args.buffer != 512:
        features.append("bench-l4-sd2k" if args.buffer == 2048 else "bench-l4-sd4k")
    if args.rate == 32000:
        features.append("bench-l4-32k")
    if args.channels == 1:
        features.append("bench-l4-mic1")
    if args.profile:
        features.append("bench-l4-profile")
    if not args.manifest:
        print(f"{args.name}: building", flush=True)
        with (out / f"{args.name}.build-driver.log").open("w") as log:
            result = subprocess.run(["rtk", "proxy", "python", "scripts/build_aardwolf.py", "--board", "l4", "--l4-features", ",".join(features), "--offline"], stdout=log, stderr=subprocess.STDOUT)
        if result.returncode:
            raise SystemExit(f"Build failed; see {log.name}")
    manifest = json.loads((args.manifest or Path("target/aardwolf/firmware/latest.json")).read_text())
    image = manifest["images"][0]
    assert set(features) - {"bench-l4-minute"} <= set(image["features"])
    assert ("bench-l4-32k" in image["features"]) == (args.rate == 32000)
    assert ("bench-l4-mic1" in image["features"]) == (args.channels == 1)
    (out / f"{args.name}-build.json").write_text(json.dumps(manifest, indent=2) + "\n")
    size = subprocess.check_output(["rtk", "proxy", "rust-size", "-A", image["elf"]], text=True)
    sections = {name: int(count) for name, count in re.findall(r"^(\.[\w.]+)\s+(\d+)\s+\d+", size, re.M)}
    used = sum(sections.get(name, 0) for name in (".data", ".bss", ".uninit"))
    memory = dict(sram1_used_bytes=used, sram1_free_bytes=98304-used, sections=sections)
    (out / f"{args.name}-memory.json").write_text(json.dumps(memory, indent=2) + "\n")
    print(f"{args.name}: capturing; SRAM1 free {98304-used} bytes", flush=True)
    result = subprocess.run(["rtk", "proxy", "python", "apps/aardwolf/tools/capture_l4.py", args.name,
                             "--evidence-dir", str(out / "evidence"), "--elf", image["elf"],
                             "--speed", "1000", "--timeout-seconds", "360"],
                            stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)
    summary = analyze(out / "evidence" / f"{args.name}.log")
    summary["memory"] = memory
    (out / f"{args.name}-result.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps({k: summary.get(k) for k in ("name", "cpu_mean_percent", "cpu_peak_percent", "clean", "final_counters", "append_max_us", "sd_recording", "logging")}), flush=True)
    raise SystemExit(0 if result.returncode == 0 and summary.get("clean") else 1)


if __name__ == "__main__":
    main()
