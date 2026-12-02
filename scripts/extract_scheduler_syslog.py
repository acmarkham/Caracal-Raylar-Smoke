"""Extract and check scheduler entries read back from the SD syslog."""
from pathlib import Path
import json
import re
import sys

path=Path(sys.argv[1])
text=path.read_text(encoding='utf-8')
lines=[line.split('SCHEDULER SYSLOG line=',1)[1] for line in text.splitlines() if 'SCHEDULER SYSLOG line=' in line]
assert 'SD SYSLOG END length=' in text, 'inspection did not reach EOF'
start=max(index for index,line in enumerate(lines) if 'revision=2026120201' in line)
selected=lines[start:]
assert 'checksum_crc32=0x7B597331' in selected[0]
transitions=[line for line in selected if ' result=' in line]
states={int(match[1],16) for line in transitions if (match:=re.search(r'->0x([0-9A-Fa-f]+)',line))}
assert states=={0,1,2}, 'not all states persisted in syslog'
assert not any('severity=Hard' in line or 'result=HardFault' in line for line in selected)
faults=[line for line in selected if 'severity=' in line]
result=dict(result='PASS', persisted_transitions=len(transitions), states=sorted(states),
            soft_faults=sum('severity=Soft' in line for line in faults), hard_faults=0, faults=faults)
path.with_suffix('.scheduler.txt').write_text('\n'.join(lines)+'\n',encoding='utf-8')
path.with_suffix('.verification.json').write_text(json.dumps(result,indent=2)+'\n',encoding='utf-8')
print(json.dumps(result,indent=2))
