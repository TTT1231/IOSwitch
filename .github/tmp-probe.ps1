$ErrorActionPreference = 'Continue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$v = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
"RESULT os $((Get-CimInstance Win32_OperatingSystem).Caption) $($v.CurrentBuild).$($v.UBR) $env:PROCESSOR_ARCHITECTURE"
$dir = 'C:\probe'; mkdir $dir, "$dir\work" -Force | Out-Null
icacls $dir /grant '*S-1-15-2-1:(OI)(CI)RX' '*S-1-15-2-2:(OI)(CI)RX' | Out-Null
$probe = "$dir\probe.exe"; Copy-Item (Get-ChildItem crates/ioswitch-terminal/target -Recurse -Filter probe.exe | Select-Object -First 1).FullName $probe
$cli = (Get-ChildItem apps/ioswitch-cli/target -Recurse -Filter ioswitch.exe | Select-Object -First 1).FullName
$codex = (Get-ChildItem (npm root -g) -Recurse -Filter codex.exe | Select-Object -First 1).FullName
"RESULT codex $(& $codex --version)"
Start-Process $probe -ArgumentList 'serve', '9099' -WindowStyle Hidden
# 机器没有 IPv6 出口，配一个假的，才分得清拦住和没有网络
$nic = (Get-NetRoute -DestinationPrefix 0.0.0.0/0 | Select-Object -First 1).InterfaceIndex
New-NetIPAddress -InterfaceIndex $nic -IPAddress 2620:0:1::2 -PrefixLength 64 -DefaultGateway 2620:0:1::1 -ErrorAction SilentlyContinue | Out-Null
Start-Sleep 4
$to = '1.1.1.1:443 8.8.8.8:53 [2606:4700:4700::1111]:443 127.0.0.1:9099'
$env:CODEX_HOME = "$dir\codex"; mkdir $env:CODEX_HOME -Force | Out-Null
$base = "sandbox_mode = `"workspace-write`"`n[sandbox_workspace_write]`nnetwork_access = NET`n[windows]`nsandbox = `"unelevated`"`nMORE`n"
function Config($net, $more) { Set-Content "$env:CODEX_HOME\config.toml" $base.Replace('NET', $net).Replace('MORE', $more) }
$n = 0
function Both($title, $line) {
    foreach ($m in 'unmarked', 'marked') {
        $script:n++; $cmd = "$dir\work\$n.cmd"; $out = "$dir\work\$n.txt"
        Set-Content $cmd "@echo off`r`ncd /d $dir\work`r`n$($line.Replace('NOTE', "$title/$m")) > $out 2>&1`r`necho exit %errorlevel% >> $out"
        if ($m -eq 'marked') { & $probe marked "$env:SystemRoot\System32\cmd.exe" /d /c $cmd } else { cmd.exe /d /c $cmd }
        "== $title $m"; Get-Content $out | Select-Object -First 14
    }
}
function Round($when) {
    Both "$when/lpac" "$probe lpac $probe try NOTE $to"
    $net = "`"$codex`" -c features.prefer_mxc=PREFER -c sandbox_mode=workspace-write -c sandbox_workspace_write.network_access=true sandbox --"
    $box = "$net $probe try NOTE $to"
    Config true ''
    Both "$when/net-unelevated" $box.Replace('PREFER', 'false')
    Both "$when/net-mxc" $box.Replace('PREFER', 'true')
    Both "$when/shell-mxc" "$($net.Replace('PREFER', 'true')) powershell -NoProfile -Command `"Set-Content made.txt ok; 'RESULT NOTE powershell wrote ' + (Get-Content made.txt)`""
    Config true 'allow_mxc = false'
    Both "$when/net-allow-mxc-false" $box.Replace('PREFER', 'true')
    Both "$when/shell-allow-mxc-false" "$($net.Replace('PREFER', 'true')) powershell -NoProfile -Command `"Set-Content made.txt ok; 'RESULT NOTE powershell wrote ' + (Get-Content made.txt)`""
}
Round 'norules'
& $cli __fence install; "RESULT install exit $LASTEXITCODE"
Round 'fence'
exit 0
