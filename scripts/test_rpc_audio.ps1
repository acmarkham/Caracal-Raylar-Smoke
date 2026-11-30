param(
    [int]$MonitorSeconds = 1800,
    [string]$OutputDirectory = 'docs/audio/rpc-rates/recordings'
)
$ErrorActionPreference = 'Stop'
$previousEpoch = $env:RPC_AUDIO_EPOCH
try {
    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $env:RPC_AUDIO_EPOCH = [string]$now
    rtk cargo build -p service-test-rpc --bin rpc-audio-rates --release --locked --offline
    if ($LASTEXITCODE -ne 0) { throw 'RPC audio build failed' }
    rtk proxy powershell -ExecutionPolicy Bypass -File scripts/firmware.ps1 service-test-rpc `
        -Bin rpc-audio-rates -NoBuild -MonitorSeconds $MonitorSeconds `
        -Until 'RPC AUDIO ALL PASS' -QuietTargetOutput
    if ($LASTEXITCODE -ne 0) { throw 'RPC audio target validation failed' }
    rtk proxy python scripts/verify_rpc_audio.py --log .probe-rs-logs/latest.log --output $OutputDirectory
    if ($LASTEXITCODE -ne 0) { throw 'RPC audio desktop decode verification failed' }
} finally {
    $env:RPC_AUDIO_EPOCH = $previousEpoch
}
