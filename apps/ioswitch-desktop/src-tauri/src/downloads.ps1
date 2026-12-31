$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$tools = Join-Path $env:USERPROFILE '.ioswitch\tools'
$names = 'ChatGPT','Claude','Antigravity','codex','claude','agy'
$codexExe = 'codex-x86_64-pc-windows-msvc.exe'
$anti = Join-Path $env:LOCALAPPDATA 'Programs\antigravity\Antigravity.exe'
$legacy = Join-Path $env:LOCALAPPDATA 'AnthropicClaude'
$action = $env:IOSW_ACTION
$index = [int]$env:IOSW_INDEX
$target = $env:IOSW_VERSION
$source = $env:IOSW_PACKAGE

function Read-Version($exe) {
    if (Test-Path -LiteralPath $exe -PathType Leaf) {
        $v = [regex]::Match([Diagnostics.FileVersionInfo]::GetVersionInfo($exe).ProductVersion + '', '\d+(\.\d+){1,3}').Value
        if ($v -and $v -notmatch '^0(\.0+)*$') { return $v }
    }
    return ''
}

function Read-CliVersion($exe) {
    $v = Read-Version $exe
    if ($v) { return $v }
    if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { return '' }
    $psi = [Diagnostics.ProcessStartInfo]::new($exe, '--version')
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.EnvironmentVariables['AGY_CLI_DISABLE_AUTO_UPDATE'] = '1'
    $p = $null
    try {
        $p = [Diagnostics.Process]::Start($psi)
        $out = $p.StandardOutput.ReadToEndAsync()
        $err = $p.StandardError.ReadToEndAsync()
        if (!$p.WaitForExit(5000)) {
            try { $p.Kill() } catch {}
            return ''
        }
        $text = $out.GetAwaiter().GetResult() + "`n" + $err.GetAwaiter().GetResult()
        if ($p.ExitCode -eq 0) {
            return [regex]::Match($text, '\d+(\.\d+){1,3}').Value
        }
    } catch {}
    finally {
        if ($p) { $p.Dispose() }
    }
    return ''
}

function Get-Installed($i) {
    if ($i -lt 2) {
        $family = @('OpenAI.Codex_2p2nqsd0c76g0','Claude_pzs8sxrjxfjjc')[$i]
        $app = Get-AppxPackage -Name ($family.Split('_')[0]) | Where-Object PackageFamilyName -eq $family | Select-Object -First 1
        if ($app) { return [string]$app.Version }
        if ($i -eq 1) { return Read-Version "$legacy\claude.exe" }
        return ''
    }
    if ($i -eq 2) { return Read-Version $anti }
    $name = $names[$i]
    $binary = if ($i -eq 3) { $codexExe } else { "$name.exe" }
    $managed = "$tools\$name"
    if (Test-Path -LiteralPath "$managed\$binary") {
        $v = Read-CliVersion "$managed\$binary"
        if ($v) { return $v }
        return [string](Get-Content -LiteralPath "$managed\version" -First 1)
    }
    $unknown = $false
    $exes = @(Get-Command "$name.exe" -All -CommandType Application -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source)
    $exes += "$env:USERPROFILE\.local\bin\$name.exe"
    if ($i -eq 5) { $exes += "$env:LOCALAPPDATA\agy\bin\$name.exe" }
    foreach ($exe in $exes) {
        if ($exe -match '\\(WindowsApps|AnthropicClaude|OpenAI\\Codex|cli\\(codex|claude|agy))\\') { continue }
        if (![IO.File]::Exists($exe)) { continue }
        $v = Read-CliVersion $exe
        if ($v) { return $v }
        $unknown = $true
    }
    if ($i -lt 5) {
        $npm = @('@openai\codex','@anthropic-ai\claude-code')[$i-3]
        foreach ($dir in $env:PATH.Split(';')) {
            $json = "$dir\node_modules\$npm\package.json"
            if ([IO.File]::Exists($json)) { return [string]((Get-Content -Raw -LiteralPath $json | ConvertFrom-Json).version) }
        }
    }
    if ($unknown) { return '已安装' }
    return ''
}

function Get-Targets($i) {
    $exe = $names[$i]
    $patterns = @(
        '\\WindowsApps\\OpenAI\.Codex_[^\\]+_2p2nqsd0c76g0\\app\\ChatGPT\.exe$',
        '\\WindowsApps\\Claude_[^\\]+_pzs8sxrjxfjjc\\app\\claude\.exe$|\\AnthropicClaude\\(app-[^\\]+\\)?claude\.exe$',
        '\\Antigravity\\Antigravity\.exe$',
        '\\(codex|codex-x86_64-pc-windows-msvc)\.exe$',
        '\\claude\.exe$',
        '\\agy\.exe$'
    )
    $session = (Get-Process -Id $PID).SessionId
    $processNames = @($exe)
    if ($i -eq 3) { $processNames += 'codex-x86_64-pc-windows-msvc' }
    foreach ($proc in Get-Process -Name $processNames -ErrorAction SilentlyContinue) {
        if ($proc.SessionId -ne $session) { continue }
        $path = $proc.Path
        if ($path -notmatch $patterns[$i]) { continue }
        if ($i -ge 3 -and $path -match '\\(WindowsApps|AnthropicClaude|OpenAI\\Codex|\.vscode[^\\]*\\extensions|cli\\(codex|claude|agy))\\') { continue }
        if ($i -ge 3) {
            $dir = [IO.Path]::GetDirectoryName($path)
            $known = $dir -eq "$tools\$exe" -or $dir -eq "$env:USERPROFILE\.local\bin" -or
                $dir -eq "$env:LOCALAPPDATA\agy\bin" -or $dir -in $env:PATH.Split(';') -or
                $path -match '\\(node_modules\\(@openai\\codex|@anthropic-ai\\claude-code)|WinGet\\Packages\\(OpenAI\.Codex|Anthropic\.ClaudeCode|Google\.AntigravityCLI))'
            if (!$known) { continue }
        }
        $proc
    }
}

function Install-Tool($i) {
    $name = $names[$i]
    $binary = if ($i -eq 3) { $codexExe } else { "$name.exe" }
    $dest = "$tools\$name"
    $stage = "$tools\$name.new"
    $old = "$tools\$name.old"
    [IO.Directory]::CreateDirectory($tools) | Out-Null
    if ([IO.Directory]::Exists($dest) -and ![IO.File]::Exists("$dest\version")) { throw '安装目录被占用' }
    if ([IO.Directory]::Exists($dest)) {
        $owned = @($binary,"version")
        if ($i -eq 3) { $owned += "bin","codex-path","codex-resources","codex-code-mode-host.exe","codex-package.json","codex-command-runner.exe","codex-windows-sandbox-setup.exe" }
        foreach ($file in [IO.Directory]::EnumerateFileSystemEntries($dest)) {
            if ([IO.Path]::GetFileName($file) -notin $owned) {
                throw "安装目录内有其他文件，请先移出 $dest"
            }
        }
    }
    if ([IO.Directory]::Exists($stage) -or [IO.Directory]::Exists($old)) { throw "请检查未完成的安装目录 $tools" }
    [IO.Directory]::CreateDirectory($stage) | Out-Null
    try {
        if ($i -eq 3) {
            Add-Type -AssemblyName System.IO.Compression.FileSystem
            # 根目录和 codex-resources 下有同名文件，沙箱还要按原来的目录找它们。
            [IO.Compression.ZipFile]::ExtractToDirectory($source,$stage)
        } else { [IO.File]::Copy($source,"$stage\$binary") }
        if (![IO.File]::Exists("$stage\$binary")) { throw '安装包中没有找到程序' }
        [IO.File]::WriteAllText("$stage\version",$target)
        if ([IO.Directory]::Exists($dest)) { [IO.Directory]::Move($dest,$old) }
        try { [IO.Directory]::Move($stage,$dest) }
        catch {
            if ([IO.Directory]::Exists($old)) { [IO.Directory]::Move($old,$dest) }
            throw
        }
        if ([IO.Directory]::Exists($old)) { [IO.Directory]::Delete($old,$true) }
    } finally {
        if ([IO.Directory]::Exists($stage)) { [IO.Directory]::Delete($stage,$true) }
    }
}

function Invoke-Package {
    if ($action -eq 'list') {
        $versions = @(foreach ($i in 0..5) { Get-Installed $i })
        return ConvertTo-Json -InputObject $versions -Compress
    }
    if ($action -notin 'close','install' -or !$source -or !$target) { throw '安装参数无效' }
    $prior = Get-Installed $index
    if ($prior -and $prior -ne '已安装' -and [version]$prior -ge [version]$target) { throw '当前版本已更新，请重新检查' }
    $running = @(Get-Targets $index)
    if ($running.Count -and $action -ne 'close') { return 'running' }
    foreach ($proc in $running) {
        if ($index -lt 3 -and !$proc.HasExited -and $proc.CloseMainWindow()) { [void]$proc.WaitForExit(3000) }
    }
    foreach ($proc in $running) {
        if (!$proc.HasExited) { $proc.Kill(); [void]$proc.WaitForExit(5000) }
    }
    if (@(Get-Targets $index).Count) { throw '程序还在运行，请关闭后重试' }
    if ($index -lt 2) {
        # 主进程退出后，Windows 仍可能有正在使用这个包的后台任务。
        try {
            Add-AppxPackage -Path $source -ForceTargetApplicationShutdown:($action -eq 'close')
        } catch {
            if ($action -ne 'close' -and ($_ | Out-String) -match '80073D02') { return 'running' }
            throw
        }
    } elseif ($index -eq 2) {
        $p = Start-Process -FilePath $source -ArgumentList '/S' -WindowStyle Hidden -Wait -PassThru
        if ($p.ExitCode -ne 0) { throw "安装失败，退出码 $($p.ExitCode)" }
    } else { Install-Tool $index }
    $installed = Get-Installed $index
    if (!$installed -or [version]$installed -lt [version]$target) { throw '没有检测到新版本，请重新检查' }
    return 'ok'
}
try { Invoke-Package }
catch { [Console]::WriteLine($_.Exception.Message); exit 1 }
