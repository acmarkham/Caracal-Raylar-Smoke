"""Compare the approved L4 stream-buffer experiments with the frozen baseline."""
import argparse
import json
from pathlib import Path
import re
import subprocess

from l4_minute_report import analyze


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--directory", type=Path, default=Path("docs/audio/l4-buffers-20261204"))
    p.add_argument("--snapshot", action="store_true")
    args = p.parse_args()
    out = args.directory
    if args.snapshot:
        (out / "source.patch").write_bytes(subprocess.check_output(["rtk", "proxy", "git", "diff"]))
    results = []
    for log in sorted((out / "evidence").glob("*.log")):
        result = analyze(log)
        text = log.read_text()
        unused = list(map(int, re.findall(r"\bunused=(\d+) guard=ok", text)))
        result["stack_min_untouched_bytes"] = min(unused) if unused else None
        memory_path = out / f"{log.stem}-memory.json"
        if not memory_path.exists():
            size = subprocess.check_output(["rtk", "proxy", "rust-size", "-A", str(log.with_suffix(".elf"))], text=True)
            sections = {name: int(count) for name, count in re.findall(r"^(\.[\w.]+)\s+(\d+)\s+\d+", size, re.M)}
            used = sum(sections.get(name, 0) for name in (".data", ".bss", ".uninit"))
            memory_path.write_text(json.dumps(dict(sram1_used_bytes=used, sram1_free_bytes=98304-used, sections=sections), indent=2) + "\n")
        result["memory"] = json.loads(memory_path.read_text())
        results.append(result)
    (out / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    for result in results:
        if "rate_hz" not in result:
            print(result)
            continue
        sd = result["sd_recording"] or {}
        writes, blocks = sd.get("writes", 0), sd.get("write_blocks", 0)
        print(f"{result['name']}: CPU {result['cpu_mean_percent']} / {result['cpu_peak_percent']}, clean={result['clean']}, append_max_us={result['append_max_us']}, SD writes={writes} blocks={blocks}, SRAM1 free={result['memory']['sram1_free_bytes']}, stack untouched={result['stack_min_untouched_bytes']}")


if __name__ == "__main__":
    main()
