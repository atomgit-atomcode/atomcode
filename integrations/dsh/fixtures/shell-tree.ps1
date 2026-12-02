$ErrorActionPreference = 'Stop'
$child = Start-Process powershell.exe -ArgumentList '-NoProfile -Command Start-Sleep 120' -PassThru -NoNewWindow
[IO.File]::WriteAllText((Join-Path $PWD 'shell-pids.tmp'), "$PID $($child.Id)")
Move-Item shell-pids.tmp shell-pids
$child.WaitForExit()
