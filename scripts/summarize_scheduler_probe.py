"""Keep a compact diagnostic record and compress the local probe trace."""
import gzip
import json
from pathlib import Path
import shutil
import sys

path = Path(sys.argv[1])
with path.open('rb') as stream:
    stream.seek(max(0, path.stat().st_size - 2_000_000))
    lines = stream.read().decode('utf-8', errors='replace').splitlines()[1:]
events = []
for line in lines:
    try:
        event = json.loads(line)
    except json.JSONDecodeError:
        continue
    message = event.get('fields', {}).get('message', '')
    if event.get('level') in ('WARN', 'ERROR') or (
        'flashing' in event.get('target', '') and any(text in message for text in (
            'Calling routine', 'Routine returned', 'content of R0', 'Loading ',
        ))
    ):
        events.append(dict(utc=event.get('timestamp'), target=event.get('target'), message=message))
summary = dict(trace=str(path), trace_bytes=path.stat().st_size, final_events=events[-20:])
path.with_suffix('.summary.json').write_text(json.dumps(summary, indent=2) + '\n', encoding='utf-8')
with path.open('rb') as source, gzip.open(str(path) + '.gz', 'wb', compresslevel=3) as output:
    shutil.copyfileobj(source, output)
path.unlink()
print(json.dumps(summary, indent=2))
