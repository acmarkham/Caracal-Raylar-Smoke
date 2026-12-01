param([int]$MonitorSeconds = 120, [string]$Probe = $env:PROBE_RS_PROBE)
$ErrorActionPreference = 'Stop'
$previousId = $env:CONFIG_TEST_ID
try {
    $probeArgs = @()
    if ($Probe) { $probeArgs = @('-Probe', $Probe) }
    $env:CONFIG_TEST_ID = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds().ToString()
    rtk cargo build -p service-test-config --release --locked --offline
    if ($LASTEXITCODE -ne 0) { throw 'Configuration target build failed' }
    rtk proxy powershell -ExecutionPolicy Bypass -File scripts/firmware.ps1 service-test-config `
        -NoBuild -MonitorSeconds $MonitorSeconds -Until 'CONFIG TARGET PHASE1 PASS' @probeArgs
    if ($LASTEXITCODE -ne 0) { throw 'Configuration first boot failed; preserve cfgtest backup files for recovery' }
    # ST-Link/probe-rs ends its RTT session on the software reset. Reconnect
    # using the same binary/test ID; normal flashing preserves journal pages.
    rtk proxy powershell -ExecutionPolicy Bypass -File scripts/firmware.ps1 service-test-config `
        -NoBuild -MonitorSeconds $MonitorSeconds -Until 'CONFIG TARGET PASS' @probeArgs
    if ($LASTEXITCODE -ne 0) { throw 'Configuration target validation failed; preserve cfgtest backup files for recovery' }
} finally {
    $env:CONFIG_TEST_ID = $previousId
}
