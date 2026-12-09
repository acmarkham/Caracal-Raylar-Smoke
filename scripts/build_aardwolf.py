"""Build Aardwolf for both boards, in isolated Cargo invocations."""
import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BOARDS = {
    'u5': ('thumbv8m.main-none-eabihf', 'STM32U595VJ', 'RaylarV1p0'),
    'l4': ('thumbv7em-none-eabihf', 'STM32L476RGTx', 'CaracalEvo'),
}

def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--board', choices=['both', *BOARDS], default='both')
    p.add_argument('--profile', choices=['release', 'debug'], default='release')
    p.add_argument('--offline', action='store_true', help='Use cached dependencies only')
    p.add_argument('--local-time', action='store_true', help='Explicit fake-GPS bench clock on both images')
    p.add_argument('--features', default='', help='Shared optional features (board selection is automatic)')
    p.add_argument('--l4-features', default='', help='L4-only bench features')
    p.add_argument('--u5-features', default='', help='U5-only optional features')
    p.add_argument('--output', type=Path, default=ROOT / 'target/aardwolf/firmware')
    a = p.parse_args()
    shared = set(filter(None, a.features.replace(' ', ',').split(',')))
    extras = {b: set(filter(None, getattr(a, b + '_features').replace(' ', ',').split(','))) for b in BOARDS}
    allowed_shared={'local-time','strict-audio','scheduler-test-clock','scheduler-sd-test','sd-diagnostics'}
    allowed_l4={'test-l4-32k-quad','bench-gps-cycle','bench-audio-ui','bench-codec','bench-local-time','bench-glitches','inspect-syslog','bench-sd-detect-bypass','bench-l4-32k','bench-l4-minute','bench-l4-mic1','bench-l4-profile','bench-l4-sd2k','bench-l4-sd4k','sd-diagnostics','sd-trace','sd-single-block-writes','sd-explicit-cmd13','sd-clock-12mhz','sd-clock-4mhz'}
    allowed_u5={'bench-external-power','bench-rx-beep','trustzone-secure','bench-u5-matrix'}
    if shared - allowed_shared or extras['l4'] - allowed_l4 or extras['u5'] - allowed_u5:
        p.error('Unsupported feature or board override; select hardware with --board and documented optional features separately')
    if a.local_time: shared.add('local-time')
    objcopy = next((shutil.which(n) for n in ('rust-objcopy', 'llvm-objcopy', 'arm-none-eabi-objcopy') if shutil.which(n)), None)
    if not objcopy: p.error('Install cargo-binutils/llvm-tools or place llvm-objcopy on PATH')
    boards = list(BOARDS) if a.board == 'both' else [a.board]
    a.output.mkdir(parents=True, exist_ok=True)
    # A unique build directory prevents an old manifest being paired with a
    # partially completed new build. latest.json is published only on success.
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S%fZ')
    run = Path(tempfile.mkdtemp(prefix=stamp+'-', dir=a.output))
    git = subprocess.check_output(['rtk','proxy','git','rev-parse','HEAD'], cwd=ROOT, text=True).strip()
    dirty = bool(subprocess.check_output(['rtk','proxy','git','status','--porcelain'], cwd=ROOT, text=True).strip())
    started = datetime.datetime.now(datetime.timezone.utc)
    env = dict(os.environ, RAYLAR_GIT_HASH=git+('-dirty' if dirty else ''),
               RAYLAR_FIRMWARE_VERSION='0.1.0', RAYLAR_BUILD_PROFILE=a.profile,
               RAYLAR_BUILD_TIMESTAMP=started.isoformat(), AARDWOLF_BUILD_UNIX=str(int(started.timestamp())))
    images = []
    for board in boards:
        target, chip, revision = BOARDS[board]
        features = sorted({'board-'+board} | shared | extras[board])
        command = ['rtk','proxy','cargo','build','-p','aardwolf','--bin','aardwolf',
                   '--no-default-features','--target',target,'--features',','.join(features),
                   '--locked','--message-format=json-render-diagnostics']
        if a.offline: command.append('--offline')
        if a.profile == 'release': command.append('--release')
        print(f'Building {board.upper()} ({target})', flush=True)
        result = subprocess.run(command, cwd=ROOT, env=dict(env,RAYLAR_BOARD_REVISION=revision), text=True, capture_output=True)
        (run/f'{board}.build.log').write_text(result.stdout+result.stderr, encoding='utf-8')
        if result.returncode:
            print(result.stdout+result.stderr, flush=True)
            raise SystemExit(result.returncode)
        # rtk proxy is needed for machine-readable Cargo JSON; rtk cargo filters
        # normal human output. Recover executable from this exact invocation.
        artifacts=[]
        for line in result.stdout.splitlines():
            try: item=json.loads(line)
            except ValueError: continue
            if item.get('reason')=='compiler-artifact' and item.get('executable') and item['target']['name']=='aardwolf':
                artifacts.append(Path(item['executable']))
        if len(artifacts)!=1: raise RuntimeError(f'Expected one executable from Cargo, see {run / (board+".build.log")}')
        elf=run/f'aardwolf-{board}.elf'; binary=run/f'aardwolf-{board}.bin'
        shutil.copyfile(artifacts[0],elf)
        subprocess.run([objcopy,'-O','binary',str(elf),str(binary)],check=True)
        laboratory=bool(set(features)&{'local-time','bench-local-time','bench-glitches','scheduler-test-clock','scheduler-sd-test','bench-u5-matrix','bench-l4-32k','bench-l4-minute','bench-l4-mic1','bench-l4-profile','bench-l4-sd2k','bench-l4-sd4k'})
        images.append(dict(board=board,target=target,chip=chip,board_revision=revision,features=features,local_time=laboratory,
                           elf=str(elf.resolve()),bin=str(binary.resolve()),
                           elf_sha256=hashlib.sha256(elf.read_bytes()).hexdigest(),
                           bin_sha256=hashlib.sha256(binary.read_bytes()).hexdigest()))
        print(f'  {elf.name}, {binary.name}',flush=True)
    record=dict(schema_version=1,package='aardwolf',source_git=git,source_dirty=dirty,
                built_utc=started.isoformat(),profile=a.profile,images=images)
    text=json.dumps(record,indent=2)+'\n'
    (run/'manifest.json').write_text(text,encoding='utf-8')
    temporary=a.output/(run.name+'.latest.tmp');temporary.write_text(text,encoding='utf-8')
    os.replace(temporary,a.output/'latest.json')
    print(f'Both images ready: {run / "manifest.json"}' if len(images)==2 else f'Image ready: {run / "manifest.json"}',flush=True)

if __name__ == '__main__':
    main()
