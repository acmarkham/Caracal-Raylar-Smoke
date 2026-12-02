$ErrorActionPreference = 'Stop'
Get-PnpDevice -PresentOnly | Where-Object { $_.InstanceId -like '*VID_0483*' } |
    Select-Object Status,FriendlyName,InstanceId | Format-List
