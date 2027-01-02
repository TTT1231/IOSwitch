# 在虚拟机的桌面里跑编译好的测试，由 start.ps1 启动。先复制到 C 盘再跑，结果写回共享文件夹的 result.log。
# 账号都是测试自己造的假账号，数据放在临时目录，不用也不读虚拟机里登录过的。不用真实节点。
param([Parameter(Mandatory)][string]$Run)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$share = $PSScriptRoot
$log = Join-Path $share 'result.log'
function Say($text) { Write-Host $text; Add-Content $log $text -Encoding UTF8 }

$local = $null
if ((Get-CimInstance Win32_ComputerSystem).Manufacturer -notmatch 'VMware') { throw '只能在虚拟机里运行' }
Set-Content $log "开始 $Run $(Get-Date -Format s)" -Encoding UTF8
try {
    $plan = Get-Content (Join-Path $share 'plan.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    foreach ($name in (Get-ChildItem Env:).Name -match '^(https?|all|no)_proxy$') { Remove-Item "Env:$name" }
    if (Test-Path $plan.local) {
        if ((Get-Item $plan.local).LinkType) { throw "$($plan.local) 是一个链接，不能覆盖" }
        Remove-Item $plan.local -Recurse -Force
    }
    $local = $plan.local
    Copy-Item (Join-Path $share 'files') $local -Recurse
    New-Item -ItemType Directory "$local\out\shots" -Force | Out-Null
    $terminals = (Get-ChildItem "$local\terminals" -Directory).FullName -join ';'
    $env:PATH = "$local;$terminals;$env:PATH"
    $env:IOSWITCH_MIHOMO = "$local\mihomo.exe"
    $env:IOSWITCH_CLI = "$local\cli\ioswitch.exe"
    $env:IOSWITCH_TEST_SHOTS = "$local\out\shots"

    $failures = 0
    foreach ($group in @($plan.groups)) {
        $queue = [Collections.Generic.Queue[string]]::new([string[]]@($group.tests))
        Say "== $($group.name) $($queue.Count)"
        $running = @()
        while ($queue.Count -or $running.Count) {
            while ($queue.Count -and $running.Count -lt $group.most) {
                $name = $queue.Dequeue()
                $file = "$local\out\$($name -replace '\W+', '-')"
                $arguments = "$(if ($group.ignored) { '--ignored ' })--exact $name"
                $program = "$local\acceptance.exe"
                # 要真的按键和点鼠标的用现在的桌面，别的放在看不到的桌面里
                if (!$group.screen) { $program, $arguments = "$local\aside.exe", "`"$program $arguments`"" }
                $process = Start-Process $program $arguments -NoNewWindow -PassThru -WorkingDirectory $local -RedirectStandardOutput "$file.out" -RedirectStandardError "$file.err"
                # 不先取一次句柄，结束后读不到状态
                $null = $process.Handle
                $running += [pscustomobject]@{ Name = $name; File = $file; Process = $process; Began = Get-Date }
            }
            Start-Sleep -Milliseconds 300
            $still = @()
            foreach ($one in $running) {
                $seconds = [int]((Get-Date) - $one.Began).TotalSeconds
                $late = $false
                if (!$one.Process.HasExited) {
                    if ($seconds -lt $group.limit) { $still += $one; continue }
                    $late = $true
                    $ErrorActionPreference = 'Continue'
                    taskkill.exe /T /F /PID $one.Process.Id 2>&1 | Out-Null
                    $ErrorActionPreference = 'Stop'
                    Start-Sleep 1
                }
                $text = @(Get-Content "$($one.File).out" -Encoding UTF8) + @(Get-Content "$($one.File).err" -Encoding UTF8)
                # 要看到这一行才算，退出码是 0 也可能是中途退出
                $ok = !$late -and ($text -match '^test result: ok\. 1 passed')
                Say "$(if ($ok) { '通过' } elseif ($late) { '超时' } else { '失败' }) $($one.Name) $seconds"
                if (!$ok) {
                    $failures++
                    foreach ($line in $text) { Add-Content $log "    $line" -Encoding UTF8 }
                }
            }
            $running = $still
        }
    }
    if ($failures) { Copy-Item "$local\out\shots" $share -Recurse -Force }
} catch {
    Say "中断 $($_.Exception.Message -replace '\s+', ' ')"
} finally {
    if ($local) { Remove-Item $local -Recurse -Force -ErrorAction SilentlyContinue }
}
Say "结束 $(Get-Date -Format s)"
