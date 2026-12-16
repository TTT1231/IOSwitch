# 只读。向测试进程返回各项的摘要，报告里不包含本机代理地址和环境变量值。
$ErrorActionPreference = 'Stop'
function Get-SettingDigest($Value) {
    $json = ConvertTo-Json -InputObject $Value -Depth 4 -Compress
    $bytes = [Text.Encoding]::UTF8.GetBytes($json)
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes))
}

$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
$proxy = Get-ItemProperty -LiteralPath $key | Select-Object ProxyEnable, ProxyServer, AutoConfigURL
$variables = 'http_proxy', 'https_proxy', 'all_proxy', 'no_proxy' | ForEach-Object {
    "$_=" + [Environment]::GetEnvironmentVariable($_, 'User')
}
$adapters = @(Get-NetAdapter | Sort-Object Name | ForEach-Object Name)
[ordered]@{
    proxy = Get-SettingDigest $proxy
    env = Get-SettingDigest $variables
    adapters = Get-SettingDigest $adapters
} | ConvertTo-Json -Compress
