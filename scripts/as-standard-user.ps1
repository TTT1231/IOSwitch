# 只在用完就销毁的 CI 机器上跑：新建一个管理员账号，以它的普通身份运行测试程序，管理员确认设成自动同意。
# CI 自己的账号是 Windows 内置的管理员，一直是管理员身份，测不了普通身份。
param(
    [Parameter(Mandatory)][string]$Program,
    [Parameter(Mandatory)][string]$Arguments,
    [int]$Minutes = 5,
    # 测试程序可能中途退出而退出码是 0，要看到这一行才算通过
    [string]$Expect = '^test result: ok\. [1-9]\d* passed'
)
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw '会新建 Windows 账号，只在 CI 跑' }
$name = 'ioswitch-test'
Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' ConsentPromptBehaviorAdmin 0
$password = ConvertTo-SecureString "Aa1!$([guid]::NewGuid())" -AsPlainText -Force
if (Get-LocalUser $name -ErrorAction SilentlyContinue) { Set-LocalUser $name -Password $password }
else {
    New-LocalUser $name -Password $password | Out-Null
    Add-LocalGroupMember -SID S-1-5-32-544 -Member $name
}
$dir = Join-Path $env:PUBLIC "ioswitch-$([guid]::NewGuid())"
New-Item -ItemType Directory $dir | Out-Null
icacls $dir /grant "${name}:(OI)(CI)F" | Out-Null
$log = "$dir\output.log"
$code = "$dir\exit.txt"
$run = "$dir\run.cmd"
$profileDir = "$env:SystemDrive\Users\$name"
$lines = @(
    '@echo off', 'chcp 65001 >nul'
    "set USERNAME=$name", "set USERPROFILE=$profileDir", "set HOMEPATH=\Users\$name"
    "set LOCALAPPDATA=$profileDir\AppData\Local", "set APPDATA=$profileDir\AppData\Roaming"
    "set TEMP=$profileDir\AppData\Local\Temp", "set TMP=$profileDir\AppData\Local\Temp"
    'set RUNNER_ENVIRONMENT=github-hosted'
    "set IOSWITCH_MIHOMO=$env:IOSWITCH_MIHOMO", "set IOSWITCH_CLI=$env:IOSWITCH_CLI"
    "set IOSWITCH_E2E_CONFIG=$env:IOSWITCH_E2E_CONFIG", "set IOSWITCH_E2E_NODE=$env:IOSWITCH_E2E_NODE"
    'if not exist "%TEMP%" mkdir "%TEMP%"', "cd /d `"$dir`""
    "`"$Program`" $Arguments > `"$log`" 2>&1"
    "(echo %ERRORLEVEL%)> `"$code`""
)
Set-Content $run $lines
$login = [pscredential]::new("$env:COMPUTERNAME\$name", $password)
$process = Start-Process cmd.exe "/d /c `"$run`"" -Credential $login -WorkingDirectory $dir -PassThru
$done = $process.WaitForExit($Minutes * 60000)
if (Test-Path $log) { Get-Content $log -Encoding utf8 }
if (!$done) {
    # 卡在哪一步，只能看当时的进程和 Windows 的安装记录
    Get-CimInstance Win32_Process | Where-Object { $_.Name -match '^(ioswitch|consent|cmd|powershell|WerFault)' } |
        Format-Table ProcessId, ParentProcessId, SessionId, Name, CommandLine -AutoSize | Out-String -Width 400
    Get-WinEvent -LogName Microsoft-Windows-AppXDeploymentServer/Operational -MaxEvents 40 -ErrorAction SilentlyContinue |
        ForEach-Object { "$($_.TimeCreated.ToString('T')) $($_.Id) $($_.Message)" }
    Stop-Process -Id $process.Id -Force
    throw '超时'
}
$passed = Select-String $log -Pattern $Expect -Encoding utf8 -Quiet
if (!$passed -or !(Test-Path $code) -or (Get-Content $code).Trim() -ne '0') { throw '没有通过' }
