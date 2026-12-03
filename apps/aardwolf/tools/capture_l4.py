"""Run a built image through ST-Link; preserve exact identity and live RTT log."""
import argparse
import datetime
import hashlib
import json
from pathlib import Path
import queue
import os
import signal
import subprocess
import threading
import time
import re

parser=argparse.ArgumentParser()
parser.add_argument('stage',help='Evidence filename prefix, e.g. bench-03')
parser.add_argument('--mode',choices=['bench','continuous','fault','inspect','scheduler','provision','scheduler-sd','startup'],default='bench')
parser.add_argument('--expected-revision',type=int,help='Required schedule revision for the SD test')
parser.add_argument('--board',choices=['l4','u5'],default='l4')
parser.add_argument('--probe',help='Explicit VID:PID:serial for the selected board')
parser.add_argument('--speed',type=int,default=100,help='SWD clock in kHz')
parser.add_argument('--probe-log',action='store_true',help='Retain a verbose probe diagnostic trace')
parser.add_argument('--evidence-dir',type=Path,default=Path('apps/aardwolf/evidence'))
parser.add_argument('--elf',type=Path,default=Path('target/thumbv7em-none-eabihf/release/aardwolf'))
parser.add_argument('--connect-under-reset',action='store_true',help='Recover a target after an interrupted flash')
parser.add_argument('--catch-hardfault',action='store_true',help='Stop at HardFault and retain a debugger stack trace')
parser.add_argument('--attach',action='store_true',help='Collect RTT from the running image without flashing or resetting')
parser.add_argument('--until',help='Override the completion marker for a finite diagnostic image')
parser.add_argument('--segments',type=int,default=2,help='Minute closures to observe in continuous mode')
parser.add_argument('--require-audio-rotation',action='store_true',help='In startup mode, also require a lossless audio rotation')
parser.add_argument('--timeout-seconds',type=int,help='Override the normal observation window for long cold starts')
args=parser.parse_args()
if Path(args.stage).name != args.stage:
    parser.error('stage must be a filename prefix')
if args.timeout_seconds is not None and args.timeout_seconds <= 0:
    parser.error('--timeout-seconds must be positive')
if args.segments <= 0:
    parser.error('--segments must be positive')
if args.mode in ('scheduler-sd', 'startup') and args.expected_revision is None:
    parser.error('--expected-revision is required for scheduler-sd/startup')
journal_start,journal_end=(0x080FF000,0x08100000) if args.board=='l4' else (0x083FC000,0x08400000)
out=args.evidence_dir;out.mkdir(parents=True,exist_ok=True)
# Freeze the image before opening USB. Later builds cannot change the image
# associated with this capture or its decode metadata.
frozen=out/(args.stage+'.elf')
frozen.write_bytes(args.elf.read_bytes())
# The shell entry point is `rtk proxy python ...`. Launch the debugger as our
# direct child so its process handle can reliably release USB on Windows.
cmd=['probe-rs','run','--chip','STM32L476RGTx','--probe','0483:3748','--speed','100','--verify','--preverify','--non-interactive','--no-catch-reset','--no-catch-hardfault','--disable-progressbars','--no-location',str(frozen)]
cmd[cmd.index('--chip')+1] = 'STM32L476RGTx' if args.board == 'l4' else 'STM32U595VJ'
cmd[cmd.index('--probe')+1] = args.probe or ('0483:3748' if args.board == 'l4' else '0483:374b')
cmd[cmd.index('--speed')+1] = str(args.speed)
if args.catch_hardfault:
    cmd.remove('--no-catch-hardfault')
    cmd.insert(-1,'--always-print-stacktrace')
if args.probe_log: cmd[-1:-1] = ['--log-file', str(out / (args.stage + '.probe.log'))]
if args.connect_under_reset:cmd.insert(-1,'--connect-under-reset')
if args.attach:
    cmd[1]='attach'
    cmd=[x for x in cmd if x not in ('--verify','--preverify','--disable-progressbars')]
record={'started_utc':datetime.datetime.now(datetime.timezone.utc).isoformat(),'command':cmd,'mode':args.mode,'source_elf':str(args.elf),'elf_sha256':hashlib.sha256(frozen.read_bytes()).hexdigest()}
timeout=args.timeout_seconds if args.timeout_seconds is not None else (1250 if args.mode=='bench' else 480)
record['timeout_seconds']=timeout
launch={}
if os.name=='nt':
    startup=subprocess.STARTUPINFO()
    startup.dwFlags|=subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow=0
    launch={'creationflags':subprocess.CREATE_NEW_PROCESS_GROUP|subprocess.CREATE_NEW_CONSOLE,'startupinfo':startup}
process=subprocess.Popen(cmd,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True,bufsize=1,**launch)
record['runner_pid']=process.pid
messages=queue.Queue()
def read_output():
    for line in process.stdout:messages.put(line)
    messages.put(None)
threading.Thread(target=read_output,daemon=True).start()
started=time.monotonic();passed=False;passed_at=None
beeps=set()
sd_selected=False
flash_object=None
gps_pps=False
transition_seen=False
audio_rotation=False
try:
    with (out/(args.stage+'.log')).open('w',encoding='utf-8') as log:
        while time.monotonic()-started < timeout:
            try:line=messages.get(timeout=1)
            except queue.Empty:
                if process.poll() is not None or passed_at and time.monotonic()-passed_at>(12 if args.mode=='fault' else 3):break
                continue
            if line is None:break
            log.write(line);log.flush();print(line.rstrip(),flush=True)
            if 'configuration source="SdCard"' in line and 'sd_error="None"' in line and 'flash_error="None"' in line:
                sd_selected=True
            if 'source=GpsPps' in line: gps_pps=True
            if 'SCHEDULER event="Transition' in line and 'result: Complete' in line: transition_seen=True
            if re.search(r'audio rotation rate=\d+ channels=\d+ dropped=0\b',line): audio_rotation=True
            match=re.search(r'SCHEDULER flash object address=0x([0-9a-fA-F]+) bytes=(\d+) revision=(\d+)',line)
            if match: flash_object={'address':int(match[1],16),'bytes':int(match[2]),'revision':int(match[3])}
            marker={'bench':'AARDWOLF L4 PASS','continuous':f'AARDWOLF L4 closed index={args.segments} ','fault':'AARDWOLF L4 FAULT code=','inspect':'SD SYSLOG END length=','scheduler':'SCHEDULER TEST COMPLETE','provision':'SCHEDULER SD PROVISION PASS','scheduler-sd':'SCHEDULER SD COMPLETE','startup':'SCHEDULED STARTUP COMPLETE'}[args.mode]
            if args.until: marker=args.until
            if args.mode in ('scheduler','scheduler-sd','startup'):
                for hz in (700,1000,1400):
                    if f'RPC BEEP hz={hz} ' in line: beeps.add(hz)
                ready=len(beeps)==3
                if args.mode == 'startup':
                    ready=gps_pps and transition_seen and (not args.require_audio_rotation or audio_rotation)
                if args.mode in ('scheduler-sd','startup'):
                    ready=ready and sd_selected and flash_object is not None and flash_object['revision']==args.expected_revision and journal_start<=flash_object['address']<journal_end
                if ready and not passed: passed=True;passed_at=time.monotonic()
            elif marker in line:passed=True;passed_at=time.monotonic()
            if args.mode != 'fault' and 'AARDWOLF L4 FAULT code=' in line:
                passed=False;break
            if any(s in line for s in ['panicked at','AARDWOLF L4 FAIL','HardFault','AARDWOLF L4 panic']):
                passed=False;break
            if args.mode in ('scheduler','scheduler-sd','provision','startup') and 'storage mount failed' in line:
                passed=False;break
            if passed_at and time.monotonic()-passed_at>(12 if args.mode=='fault' else 3):break
finally:
    if process.poll() is None:
        # Give probe-rs its Ctrl-C/Break cleanup path instead of terminating
        # during USB I/O, which can leave the Windows ST-Link endpoint wedged.
        if os.name=='nt':
            helper='import ctypes; k=ctypes.windll.kernel32; k.FreeConsole(); ok=k.AttachConsole('+str(process.pid)+'); k.SetConsoleCtrlHandler(None,True); sent=k.GenerateConsoleCtrlEvent(1,'+str(process.pid)+'); k.FreeConsole(); raise SystemExit(0 if ok and sent else 1)'
            subprocess.run([os.sys.executable,'-c',helper],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        else:process.send_signal(signal.SIGINT)
    try:process.wait(timeout=10);record['console_stop_completed']=True
    except subprocess.TimeoutExpired:
        record['console_stop_completed']=False;process.terminate()
    try:process.wait(timeout=10)
    except subprocess.TimeoutExpired:process.kill();process.wait()
record.update({'pass':passed,'host_seconds':time.monotonic()-started,'monitor_exit_code':process.returncode,'scheduler_beeps_hz':sorted(beeps),'sd_selected':sd_selected,'flash_object':flash_object,'gps_pps':gps_pps,'transition_seen':transition_seen,'audio_rotation':audio_rotation})
(out/(args.stage+'.json')).write_text(json.dumps(record,indent=2)+'\n')
print(args.stage,'PASS' if passed else 'FAIL',flush=True)
raise SystemExit(0 if passed else 1)
