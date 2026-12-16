# 由受管 PowerShell 执行。调用方只传固定用例名和临时工作目录。
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$PSNativeCommandUseErrorActionPreference = $true
[Console]::OutputEncoding = [Text.Encoding]::UTF8

function Require-Tool([string]$Name) {
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) { exit 2 }
}

function Test-DownloadedPackage {
    $package = Get-Content -LiteralPath 'node_modules/is-number/package.json' -Raw | ConvertFrom-Json
    if ($package.name -ne 'is-number' -or $package.version -ne '7.0.0' -or
        (Get-Item -LiteralPath 'node_modules/is-number/index.js').Length -le 0) { exit 1 }
}

Set-Location -LiteralPath $work
# 即使入口在两次命令间发生了变化，也先核对本次 PowerShell 实际继承的环境。
if ($env:http_proxy -ne $listener -or $env:https_proxy -ne $listener -or
    $env:no_proxy -ne 'localhost,127.0.0.1' -or $env:NODE_USE_ENV_PROXY -ne '1' -or
    $env:all_proxy -or $env:ftp_proxy -or $env:npm_config_proxy -or
    $env:npm_config_https_proxy -or $env:npm_config_noproxy) { exit 3 }
switch ($case) {
    'env' {
        'ok'
    }
    'explicit' {
        Require-Tool curl.exe
        curl.exe -fsS --max-time 15 --noproxy '' -x $listener https://api.ipify.org
    }
    'curl' {
        Require-Tool curl.exe
        curl.exe -fsS --max-time 15 https://api.ipify.org
    }
    'offline' {
        Require-Tool curl.exe
        $PSNativeCommandUseErrorActionPreference = $false
        $body = curl.exe -fsS --max-time 15 https://api.ipify.org
        if ($LASTEXITCODE -and -not $body) { 'blocked'; exit 0 }
        exit 1
    }
    'child' {
        Require-Tool curl.exe
        Require-Tool pwsh
        pwsh -NoProfile -NonInteractive -Command 'curl.exe -fsS --max-time 15 https://api.ipify.org; exit $LASTEXITCODE'
    }
    'cmd' {
        Require-Tool cmd.exe
        Require-Tool curl.exe
        cmd.exe /d /c curl.exe -fsS --max-time 15 https://api.ipify.org
    }
    'job' {
        Require-Tool Start-Job
        Require-Tool curl.exe
        $job = Start-Job { curl.exe -fsS --max-time 15 https://api.ipify.org; if ($LASTEXITCODE) { throw 'curl' } }
        Receive-Job -Job $job -Wait -AutoRemoveJob
    }
    'python' {
        Require-Tool python
        python -c "import urllib.request as r; print(r.urlopen('https://api.ipify.org', timeout=15).read().decode())"
    }
    'fetch' {
        Require-Tool node
        node -e "fetch('https://api.ipify.org',{signal:AbortSignal.timeout(15000)}).then(r=>r.text()).then(console.log)"
    }
    'https' {
        Require-Tool node
        node -e "require('node:https').get('https://api.ipify.org',r=>r.pipe(process.stdout))"
    }
    'powershell' {
        Invoke-RestMethod https://api.ipify.org -TimeoutSec 15
    }
    'git-query' {
        Require-Tool git
        $head = git ls-remote https://github.com/MetaCubeX/mihomo HEAD
        if ($LASTEXITCODE -or $head -notmatch '^[a-f0-9]{40,64}\s+HEAD$') { exit 1 }
        'ok'
    }
    'npm-query' {
        Require-Tool npm
        $version = npm view typescript version --registry=https://registry.npmjs.org --cache=./cache --prefer-online --fetch-retries=1
        if ($LASTEXITCODE -or $version -notmatch '^\d+\.\d+\.\d+') { exit 1 }
        'ok'
    }
    'clone' {
        Require-Tool git
        $env:GIT_TERMINAL_PROMPT = '0'
        git clone --quiet --depth 1 https://github.com/octocat/Hello-World.git repo
        if ($LASTEXITCODE) { exit 1 }
        $head = git -C repo rev-parse --verify HEAD
        if ($LASTEXITCODE -or $head -notmatch '^[a-f0-9]{40,64}$' -or
            (Get-Item -LiteralPath 'repo/README').Length -le 0) { exit 1 }
        'ok'
    }
    { $_ -in 'npm', 'pnpm' } {
        Require-Tool $case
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
        Require-Tool python
        $pip = python -c "import importlib.util; print(bool(importlib.util.find_spec('pip')))"
        if ($pip -ne 'True') { exit 2 }
        python -m pip download --no-cache-dir --no-deps --disable-pip-version-check --no-input --retries 1 --timeout 15 --only-binary=:all: --index-url https://pypi.org/simple idna==3.10 | Out-Null
        if ($LASTEXITCODE) { exit 1 }
        python -c "import sys; from zipfile import ZipFile; z=ZipFile('idna-3.10-py3-none-any.whl'); sys.exit(0 if z.testzip() is None and z.read('idna/__init__.py') else 1)"
        if ($LASTEXITCODE) { exit 1 }
        'ok'
    }
    default { exit 1 }
}
if ($LASTEXITCODE) { exit 1 }
