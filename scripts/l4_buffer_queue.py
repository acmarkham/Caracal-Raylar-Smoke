"""Run a saved sequence of L4 buffer cases with exclusive probe ownership."""
import argparse
import json
from pathlib import Path
import subprocess


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("plan", type=Path)
    args = p.parse_args()
    failed = []
    for case in json.loads(args.plan.read_text()):
        command = ["rtk", "proxy", "python", "scripts/l4_buffer_case.py", case["name"],
                   "--buffer", str(case["buffer"]), "--rate", str(case["rate"]),
                   "--channels", str(case["channels"]), "--manifest", case["manifest"]]
        if case.get("profile"):
            command.append("--profile")
        if subprocess.run(command).returncode:
            failed.append(case["name"])
    print("Failed cases:", failed, flush=True)
    raise SystemExit(bool(failed))


if __name__ == "__main__":
    main()
