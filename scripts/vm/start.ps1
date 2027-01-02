# 经 SSH 在虚拟机里运行：看能不能开始，装好断网保护，再用计划任务在登录着的桌面里启动 run.ps1。
# SSH 里看不到桌面，不能直接跑。第一个词是给 scripts/vm.ts 认的：BUSY 等一会儿再来，FAIL 要人处理，STARTED 开始了。
# 带 -Check 只看能不能开始，能就回 READY。
param([string]$Run, [string]$Who, [switch]$Check)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try {
    if (!$env:SSH_CONNECTION -or (Get-CimInstance Win32_ComputerSystem).Manufacturer -notmatch 'VMware') { throw '只能经 SSH 在虚拟机里运行' }
    # 本机的排队管不到的：上一个会话中途退出，它的测试还在跑；或者有人直接在虚拟机里跑
    $task = Get-ScheduledTask -TaskName 'ioswitch*' -ErrorAction SilentlyContinue | Where-Object { $_.State -eq 'Running' -and $_.TaskName -notlike '*Collector*' } | Select-Object -First 1
    if ($task) { "BUSY $(if ($task.Description) { $task.Description } else { $task.TaskName })"; exit }
    if (Get-Process acceptance, aside -ErrorAction SilentlyContinue) { 'BUSY 有人直接在虚拟机里跑测试'; exit }
    if (Get-Process ioswitch-desktop -ErrorAction SilentlyContinue) { throw '虚拟机里开着 IOSwitch，先从托盘退出' }
    $names = 'ChatGPT', 'Claude', 'Antigravity', 'Code', 'WindowsTerminal', 'mintty', 'wezterm-gui', 'alacritty'
    if ($open = @(Get-Process $names -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Name -Unique)) { throw "虚拟机里开着 $($open -join '、')，先关掉，托盘里的也要" }
    if (Get-Process LogonUI -ErrorAction SilentlyContinue) { throw '虚拟机锁屏了，先解锁' }
    $owners = @(Get-CimInstance Win32_Process -Filter "Name='explorer.exe'" | Where-Object SessionId -gt 0 | ForEach-Object { (Invoke-CimMethod $_ -MethodName GetOwner).User })
    if ($owners -notcontains $env:USERNAME) { throw "虚拟机的桌面上没有登录 $env:USERNAME" }
    if ($Check) { 'READY'; exit }

    $tool = Join-Path $env:TEMP "ioswitch-fence-$Run"
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'files\cli') $tool -Recurse -Force
    & "$tool\ioswitch.exe" __fence install | Out-Null
    $code = $LASTEXITCODE
    Remove-Item $tool -Recurse -Force -ErrorAction SilentlyContinue
    if ($code) { throw "断网保护没有装上，退出码 $code" }

    $action = New-ScheduledTaskAction -Execute powershell.exe -Argument "-NoProfile -ExecutionPolicy Bypass -File `"$PSScriptRoot\run.ps1`" -Run $Run"
    $principal = New-ScheduledTaskPrincipal -UserId "$env:COMPUTERNAME\$env:USERNAME" -LogonType Interactive -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Hours 2)
    Register-ScheduledTask -TaskName ioswitch-vm -Description $Who -Action $action -Principal $principal -Settings $settings -Force | Out-Null
    Start-ScheduledTask -TaskName ioswitch-vm
    'STARTED'
} catch {
    "FAIL $($_.Exception.Message -replace '\s+', ' ')"
}
