# 由受管 PowerShell 执行。调用方只传固定用例名和临时工作目录。
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$PSNativeCommandUseErrorActionPreference = $true
[Console]::OutputEncoding = [Text.Encoding]::UTF8

function Test-Tool([string]$Name) {
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) { exit 2 }
}

function Test-DownloadedPackage {
    $package = Get-Content -LiteralPath 'node_modules/is-number/package.json' -Raw | ConvertFrom-Json
    if ($package.name -ne 'is-number' -or $package.version -ne '7.0.0' -or
        (Get-Item -LiteralPath 'node_modules/is-number/index.js').Length -le 0) { exit 1 }
}

# IP 和 DNS 检测：依次访问 $extra 里用空格分开的地址，每个只请求一次，间隔 1 秒，不跟随跳转，最多等 15 秒。
# 记下状态码、传输错误和正文，要不要重试由调用方按返回内容决定。只输出 JSON。
function Get-Urls {
    $PSNativeCommandUseErrorActionPreference = $false
    $results = @()
    $first = $true
    foreach ($url in $extra -split ' ') {
        if (-not $first) { Start-Sleep -Seconds 1 }
        $first = $false
        $file = Join-Path $work ([guid]::NewGuid().ToString('n'))
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $info = curl.exe -sS --max-time 15 -o $file -w '%{http_code} %{local_port}' $url 2>$null
        $code, $port = "$info" -split ' '
        # 传输中断时 curl 仍会给出已收到的状态码，同时退出码非零，例如 18 表示正文不完整。
        $attempt = [ordered]@{ status = [int]($code -as [int]); local_port = [int]($port -as [uint16]); ms = $watch.ElapsedMilliseconds }
        if ($LASTEXITCODE) { $attempt.error = "curl $LASTEXITCODE" }
        # 空文件读出来是 $null，统一成空字符串，避免整批 JSON 解析失败。
        $body = ''
        if (Test-Path -LiteralPath $file) {
            $text = Get-Content -LiteralPath $file -Raw
            if ($null -ne $text) { $body = [string]$text }
            Remove-Item -LiteralPath $file
        }
        if ($body.Length -gt 4096) { $body = $body.Substring(0, 4096) }
        $results += [ordered]@{ url = $url; attempts = @($attempt); body = $body }
    }
    ConvertTo-Json -InputObject @($results) -Depth 5 -Compress
}

$nodeGet = @'
const out = [];
for (const [i, url] of process.argv.slice(2).entries()) {
    if (i) await new Promise((r) => setTimeout(r, 1000));
    const start = Date.now();
    // 收到响应头就记下状态码，正文中断时仍保留，例如 429 后连接断开。
    const attempt = { status: 0, ms: 0 };
    let body = '';
    try {
        const res = await fetch(url, { redirect: 'manual', signal: AbortSignal.timeout(15000) });
        attempt.status = res.status;
        body = (await res.text()).slice(0, 4096);
    } catch (e) {
        body = '';
        attempt.error = String(e.cause?.code ?? e.name);
    }
    attempt.ms = Date.now() - start;
    out.push({ url, attempts: [attempt], body });
}
console.log(JSON.stringify(out));
'@

$pythonGet = @'
import json, sys, time
import urllib.error, urllib.request

class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None

opener = urllib.request.build_opener(NoRedirect)
out = []
for i, url in enumerate(sys.argv[1:]):
    if i:
        time.sleep(1)
    start = time.monotonic()
    attempt = {"status": 0, "ms": 0}
    body = ""
    try:
        try:
            res = opener.open(url, timeout=15)
        except urllib.error.HTTPError as e:
            res = e
        attempt["status"] = res.status
        body = res.read().decode("utf-8", "replace")[:4096]
    except Exception as e:
        attempt["error"] = type(e).__name__
    attempt["ms"] = int((time.monotonic() - start) * 1000)
    out.append({"url": url, "attempts": [attempt], "body": body})
print(json.dumps(out))
'@

# 用 PowerShell 自己的网络请求访问，输出格式和上面相同。正文中断时拿不到状态码，记 0。
function Get-UrlsByPowerShell {
    $results = @()
    foreach ($url in $extra -split ' ') {
        if ($results) { Start-Sleep -Seconds 1 }
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $attempt = [ordered]@{ status = 0; ms = 0 }
        $body = ''
        try {
            # 不跟随跳转时，跳转响应会附带一条非终止错误，响应照样返回。
            $res = Invoke-WebRequest $url -TimeoutSec 15 -MaximumRedirection 0 -SkipHttpErrorCheck -ErrorAction SilentlyContinue
            $attempt.status = [int]$res.StatusCode
            $body = if ($res.Content -is [byte[]]) { [Text.Encoding]::UTF8.GetString($res.Content) } else { [string]$res.Content }
        } catch { $attempt.error = $_.Exception.GetType().Name }
        $attempt.ms = $watch.ElapsedMilliseconds
        if ($body.Length -gt 4096) { $body = $body.Substring(0, 4096) }
        $results += [ordered]@{ url = $url; attempts = @($attempt); body = $body }
    }
    ConvertTo-Json -InputObject @($results) -Depth 5 -Compress
}

Set-Location -LiteralPath $work
# 即使入口在两次命令间发生了变化，也先核对本次 PowerShell 实际继承的环境。
if ($env:http_proxy -ne $listener -or $env:https_proxy -ne $listener -or
    $env:no_proxy -ne 'localhost,127.0.0.1' -or $env:NODE_USE_ENV_PROXY -ne '1' -or
    $env:npm_config_proxy -ne $env:http_proxy -or $env:npm_config_https_proxy -ne $env:http_proxy -or
    $env:npm_config_noproxy -ne $env:no_proxy -or $env:PIP_PROXY -ne $env:http_proxy -or
    $env:all_proxy -or $env:ftp_proxy) { exit 3 }
switch ($case) {
    'env' {
        'ok'
    }
    'explicit' {
        Test-Tool curl.exe
        curl.exe -fsS --max-time 15 --noproxy '' -x $listener https://api.ipify.org
    }
    'curl' {
        Test-Tool curl.exe
        curl.exe -fsS --max-time 15 https://api.ipify.org
    }
    'offline' {
        Test-Tool curl.exe
        $PSNativeCommandUseErrorActionPreference = $false
        $body = curl.exe -fsS --max-time 15 https://api.ipify.org
        if ($LASTEXITCODE -and -not $body) { 'blocked'; exit 0 }
        exit 1
    }
    'child' {
        Test-Tool curl.exe
        Test-Tool pwsh
        pwsh -NoProfile -NonInteractive -Command 'curl.exe -fsS --max-time 15 https://api.ipify.org; exit $LASTEXITCODE'
    }
    'cmd' {
        Test-Tool cmd.exe
        Test-Tool curl.exe
        cmd.exe /d /c curl.exe -fsS --max-time 15 https://api.ipify.org
    }
    'job' {
        Test-Tool Start-Job
        Test-Tool curl.exe
        $job = Start-Job { curl.exe -fsS --max-time 15 https://api.ipify.org; if ($LASTEXITCODE) { throw 'curl' } }
        Receive-Job -Job $job -Wait -AutoRemoveJob
    }
    'python' {
        Test-Tool python
        python -c "import urllib.request as r; print(r.urlopen('https://api.ipify.org', timeout=15).read().decode())"
    }
    'fetch' {
        Test-Tool node
        node -e "fetch('https://api.ipify.org',{signal:AbortSignal.timeout(15000)}).then(r=>r.text()).then(console.log)"
    }
    'https' {
        Test-Tool node
        node -e "require('node:https').get('https://api.ipify.org',r=>r.pipe(process.stdout))"
    }
    'powershell' {
        Invoke-RestMethod https://api.ipify.org -TimeoutSec 15
    }
    'git-query' {
        Test-Tool git
        $head = git ls-remote https://github.com/MetaCubeX/mihomo HEAD
        if ($LASTEXITCODE -or $head -notmatch '^[a-f0-9]{40,64}\s+HEAD$') { exit 1 }
        'ok'
    }
    'npm-query' {
        Test-Tool npm
        $version = npm view typescript version --registry=https://registry.npmjs.org --cache=./cache --prefer-online --fetch-retries=1
        if ($LASTEXITCODE -or $version -notmatch '^\d+\.\d+\.\d+') { exit 1 }
        'ok'
    }
    'clone' {
        Test-Tool git
        $env:GIT_TERMINAL_PROMPT = '0'
        git clone --quiet --depth 1 https://github.com/octocat/Hello-World.git repo
        if ($LASTEXITCODE) { exit 1 }
        $head = git -C repo rev-parse --verify HEAD
        if ($LASTEXITCODE -or $head -notmatch '^[a-f0-9]{40,64}$' -or
            (Get-Item -LiteralPath 'repo/README').Length -le 0) { exit 1 }
        'ok'
    }
    { $_ -in 'npm', 'pnpm' } {
        Test-Tool $case
        '{"name":"ioswitch-e2e","private":true,"dependencies":{"is-number":"7.0.0"}}' | Set-Content -LiteralPath package.json
        $options = @('install', '--registry=https://registry.npmjs.org', '--ignore-scripts')
        if ($case -eq 'npm') {
            npm @options --no-audit --no-fund --no-package-lock --cache=./cache --fetch-retries=1 | Out-Null
        } else {
            pnpm @options --store-dir=./store --config.cache-dir=./cache --config.fetch-retries=1 --no-frozen-lockfile | Out-Null
        }
        if ($LASTEXITCODE) { exit 1 }
        Test-DownloadedPackage
        'ok'
    }
    'pip' {
        Test-Tool python
        $pip = python -c "import importlib.util; print(bool(importlib.util.find_spec('pip')))"
        if ($pip -ne 'True') { exit 2 }
        python -m pip download --no-cache-dir --no-deps --disable-pip-version-check --no-input --retries 1 --timeout 15 --only-binary=:all: --index-url https://pypi.org/simple idna==3.10 | Out-Null
        if ($LASTEXITCODE) { exit 1 }
        python -c "import sys; from zipfile import ZipFile; z=ZipFile('idna-3.10-py3-none-any.whl'); sys.exit(0 if z.testzip() is None and z.read('idna/__init__.py') else 1)"
        if ($LASTEXITCODE) { exit 1 }
        'ok'
    }
    'get-curl' {
        Test-Tool curl.exe
        Get-Urls
        exit 0
    }
    'get-node' {
        Test-Tool node
        Set-Content -LiteralPath get.mjs -Value $nodeGet
        node get.mjs @($extra -split ' ')
    }
    'get-python' {
        Test-Tool python
        Set-Content -LiteralPath get.py -Value $pythonGet
        python get.py @($extra -split ' ')
    }
    'get-powershell' {
        Get-UrlsByPowerShell
    }
    'dns-cache' {
        # 只读：不清空缓存，不改系统设置。Get-DnsClientCache -Entry 查不到时会抛异常，所以用 CIM 定向查询。
        $result = [ordered]@{}
        try { $result.service = [string](Get-Service -Name Dnscache).Status } catch { $result.service_error = "$_" }
        try {
            $key = Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Services\Dnscache\Parameters'
            $result.max_ttl = $key.PSObject.Properties['MaxCacheTtl']?.Value
        } catch { $result.ttl_error = "$_" }
        $result.entries = @(foreach ($domain in $extra -split ' ') {
                try {
                    $rows = @(Get-CimInstance -Namespace ROOT/StandardCimv2 -ClassName MSFT_DNSClientCache -Filter "Entry = '$domain'")
                    [ordered]@{ domain = $domain; count = $rows.Count }
                } catch { [ordered]@{ domain = $domain; error = "$_" } }
            })
        ConvertTo-Json -InputObject $result -Depth 4 -Compress
    }
    default { exit 1 }
}
if ($LASTEXITCODE) { exit 1 }
