"""Record host scheduler test results and probe availability without modifying firmware."""
import datetime
import json
from pathlib import Path
import subprocess

out = Path('docs/scheduler/evidence')
out.mkdir(parents=True, exist_ok=True)
results = []
cases = [
    ('host', ['cargo', 'test', '-p', 'raylar-scheduler-service', '-p', 'raylar-config-service', '-p', 'raylar-rpc-service', '-p', 'aardwolf-common', '--lib', '--target', 'x86_64-pc-windows-msvc', '--offline']),
    ('host-l4', ['cargo', 'test', '-p', 'aardwolf-common', '--lib', '--features', 'profile-l4', '--target', 'x86_64-pc-windows-msvc', '--offline']),
    ('host-fake-gps', ['cargo', 'test', '-p', 'aardwolf-common', '--lib', '--features', 'scheduler-test-clock', '--target', 'x86_64-pc-windows-msvc', '--offline']),
    ('probes', ['probe-rs', 'list']),
]
for name, args in cases:
    result = subprocess.run(['rtk', 'proxy', *args], capture_output=True, text=True)
    log = out / (name + '.log')
    log.write_text(result.stdout + result.stderr, encoding='utf-8')
    unavailable = name == 'probes' and 'No debug probes were found' in result.stdout
    status = 'BLOCKED' if unavailable else ('PASS' if result.returncode == 0 else 'FAIL')
    results.append(dict(name=name, command=args, exit_code=result.returncode, status=status, log=str(log)))
    print(name, status, flush=True)
    if result.returncode:
        print((result.stdout + result.stderr)[-5000:], flush=True)
(out / 'results.json').write_text(json.dumps(dict(utc=datetime.datetime.now(datetime.timezone.utc).isoformat(), results=results), indent=2) + '\n', encoding='utf-8')
raise SystemExit(1 if any(item['exit_code'] for item in results) else 0)
