param([Parameter(Mandatory=$true)][string]$Stage)
$ErrorActionPreference = 'Stop'
$matches = Get-CimInstance Win32_Process | Where-Object {
    $_.Name -eq 'probe-rs.exe' -and $_.CommandLine -like "*$Stage.elf*"
}
foreach ($owned in $matches) {
    $helper = 'import ctypes; k=ctypes.windll.kernel32; k.FreeConsole(); ok=k.AttachConsole(' + $owned.ProcessId + '); k.SetConsoleCtrlHandler(None,True); sent=k.GenerateConsoleCtrlEvent(1,' + $owned.ProcessId + '); k.FreeConsole(); raise SystemExit(0 if ok and sent else 1)'
    rtk proxy python -c $helper
}
