# Axon 全仓门禁执行器：命令与 .github/workflows/ci.yml 逐条对齐（Windows 可运行子集）。
#
# 为什么需要「隔离运行」这一步：
#   凡是会执行仓库代码的门禁（cargo test、性能测量）都会打开运行态库。运行态根由
#   USERPROFILE/HOME 推导，测试不做隔离就会连到真实的 ~/.axon，与真实 daemon 抢租约与
#   写锁：真实 daemon 会因 lease fencing 自行退出，桌面端随即报「网关响应超时」。
#   因此在临时的 USERPROFILE/HOME 下执行，并显式钉死 CARGO_HOME/RUSTUP_HOME
#   （切了 USERPROFILE 之后 cargo 默认会去找 <USERPROFILE>\.cargo）。
#
# 为什么不能只设 AXON_RUNTIME_ROOT：
#   runtime_axon_root_path 对「由真实 home 派生的配置路径」仍会回落成 config 所在目录，
#   只设运行态环境变量挡不住这条路，必须连 USERPROFILE/HOME 一起切。
#
# 真实环境守卫：
#   开工前记录真实 daemon 的 PID，收工时校验它仍在且 PID 未变。门禁一旦波及真实运行，
#   直接判失败并点名，而不是让「跑门禁把服务跑挂」静默发生。
[CmdletBinding()]
param(
    # 仓库根目录；缺省取本脚本上一级目录。
    [string]$RepoRoot = (Split-Path -Parent $PSScriptRoot),
    # 只跑指定门禁（按名字模糊匹配），便于定向复测；空表示全跑。
    [string[]]$Only = @(),
    # 失败时保留隔离舞台便于取证；成功时自动清理。
    [switch]$KeepStage
)

$ErrorActionPreference = 'Continue'
$utf8 = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = $utf8
$PSStyle.OutputRendering = 'PlainText'
Set-Location $RepoRoot

$results = [System.Collections.Generic.List[object]]::new()
$script:lastCode = 0

# 隔离舞台：临时用户主目录与其下的 .axon 运行态根。
$stageRoot = Join-Path ([IO.Path]::GetTempPath()) ("axon-gate-stage-" + (Get-Date -Format "yyyyMMdd-HHmmss"))
$stageHome = Join-Path $stageRoot 'home'
$stageAxonRoot = Join-Path $stageHome '.axon'
New-Item -ItemType Directory -Force $stageAxonRoot | Out-Null
$realProfile = [Environment]::GetFolderPath('UserProfile')
# 钉死真实工具链目录：切了 USERPROFILE 之后 cargo 默认会去找 <USERPROFILE>\.cargo。
$realCargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $realProfile '.cargo' }
$realRustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $realProfile '.rustup' }

Write-Host "[gate] 隔离舞台：$stageRoot" -ForegroundColor Cyan
Write-Host "[gate] 真实工具链：CARGO_HOME=$realCargoHome RUSTUP_HOME=$realRustupHome" -ForegroundColor Cyan

function Get-RealDaemonPid {
    $pidFile = Join-Path $realProfile '.axon\data\daemon.pid'
    if (-not (Test-Path $pidFile)) { return 0 }
    $value = 0
    $raw = Get-Content -LiteralPath $pidFile -Raw -ErrorAction SilentlyContinue
    if ($raw -and [int]::TryParse($raw.Trim(), [ref]$value)) { return $value }
    return 0
}

$realDaemonPidBefore = Get-RealDaemonPid
Write-Host "[gate] 真实 daemon PID（开工前）：$realDaemonPidBefore" -ForegroundColor Cyan

# 在隔离环境里执行：临时 USERPROFILE/HOME + 临时运行态根，工具链目录显式钉回真实值。
function Invoke-Isolated([scriptblock]$action) {
    $saved = @{
        USERPROFILE       = $env:USERPROFILE
        HOME              = $env:HOME
        CARGO_HOME        = $env:CARGO_HOME
        RUSTUP_HOME       = $env:RUSTUP_HOME
        AXON_RUNTIME_ROOT = $env:AXON_RUNTIME_ROOT
        AXON_CONFIG_PATH  = $env:AXON_CONFIG_PATH
    }
    $env:USERPROFILE = $stageHome
    $env:HOME = $stageHome
    $env:CARGO_HOME = $realCargoHome
    $env:RUSTUP_HOME = $realRustupHome
    $env:AXON_RUNTIME_ROOT = $stageAxonRoot
    $env:AXON_CONFIG_PATH = Join-Path $stageAxonRoot 'config.toml'
    try {
        & $action
    } finally {
        foreach ($key in $saved.Keys) {
            if ($null -eq $saved[$key]) { Remove-Item "Env:$key" -ErrorAction SilentlyContinue }
            else { Set-Item "Env:$key" $saved[$key] }
        }
    }
}

function Invoke-Gate([string]$name, [scriptblock]$action) {
    if ($Only.Count -gt 0 -and -not ($Only | Where-Object { $name -like "*$_*" })) {
        Write-Host "[gate] 跳过（不在 -Only 列表）：$name" -ForegroundColor DarkGray
        return
    }
    Write-Host "`n===== [GATE] $name =====" -ForegroundColor Cyan
    $started = Get-Date
    $code = 0
    try {
        & $action
        if ($null -ne $LASTEXITCODE) { $code = $LASTEXITCODE }
    } catch {
        Write-Host "[gate error] $($_.Exception.Message)" -ForegroundColor Red
        $code = 1
    }
    $elapsed = [int]((Get-Date) - $started).TotalSeconds
    $status = if ($code -eq 0) { 'PASS' } else { "FAIL($code)" }
    $color = if ($code -eq 0) { 'Green' } else { 'Red' }
    Write-Host "===== [GATE] $name -> $status ($elapsed s) =====" -ForegroundColor $color
    $results.Add([pscustomobject]@{ Gate = $name; Status = $status; Seconds = $elapsed })
    $script:lastCode = $code
}

function Resolve-GitBash {
    # PATH 上可能同时存在多个 git（例如 Git for Windows 与 UGit 自带的 git）：
    # 只取第一个，否则 Split-Path/Join-Path 会返回数组，最后拼成一条非法命令。
    $git = Get-Command git -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $git) { return $null }
    $gitRoot = Split-Path -Parent (Split-Path -Parent $git.Source)
    foreach ($candidate in @((Join-Path $gitRoot 'bin\bash.exe'), (Join-Path $gitRoot 'usr\bin\bash.exe'))) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return [string]$candidate }
    }
    return $null
}

# 1) 文档门禁
Invoke-Gate 'verify-docs.ps1' { & pwsh -NoProfile -File ./tools/verify-docs.ps1 }

# 2) 架构与文档一致性门禁
Invoke-Gate 'verify-architecture.ps1' { & pwsh -NoProfile -File ./tools/verify-architecture.ps1 }

# 3) 空白与冲突痕迹
Invoke-Gate 'git diff --check' {
    $unstaged = git diff --check
    $staged = git diff --cached --check
    $all = @($unstaged) + @($staged)
    if ($all) { $all; $global:LASTEXITCODE = 1 }
}

# 4) 格式检查
Invoke-Gate 'cargo fmt --all --check' { cargo fmt --all --check }

# 5) 编译期 lint 豁免检查
Invoke-Gate 'check-no-lint-allows.sh' {
    $bash = Resolve-GitBash
    if (-not $bash) { Write-Host 'git bash 不可用，无法执行该脚本'; $global:LASTEXITCODE = 1; return }
    & $bash ./tools/check-no-lint-allows.sh
}

# 6) 编译检查（只编译不执行，不需要隔离）
Invoke-Gate 'cargo check --locked --workspace --all-targets --all-features' {
    cargo check --locked --workspace --all-targets --all-features 2>&1 | Select-Object -Last 20
}

# 7) Clippy 静态分析（只编译不执行，不需要隔离）
Invoke-Gate 'cargo clippy --locked --workspace --all-targets --all-features -D warnings' {
    cargo clippy --locked --workspace --all-targets --all-features -- -D warnings 2>&1 | Select-Object -Last 40
}

# 8) 单元测试：必须隔离，测试会打开运行态库
Invoke-Gate 'cargo test --locked --workspace --all-features' {
    Invoke-Isolated { cargo test --locked --workspace --all-features 2>&1 | Select-Object -Last 60 }
}

# 9) 前端：桌面端 UI
if (Test-Path ./crates/axon-desktop/ui/package.json) {
    Invoke-Gate 'desktop ui: npm ci + build' {
        npm --prefix crates/axon-desktop/ui ci 2>&1 | Select-Object -Last 6
        if ($LASTEXITCODE -ne 0) { return }
        npm --prefix crates/axon-desktop/ui run build 2>&1 | Select-Object -Last 8
    }
    Invoke-Gate 'desktop ui: lint + test' {
        npm --prefix crates/axon-desktop/ui run lint 2>&1 | Select-Object -Last 20
        $lintCode = $LASTEXITCODE
        npm --prefix crates/axon-desktop/ui test 2>&1 | Select-Object -Last 25
        if ($lintCode -ne 0) { $global:LASTEXITCODE = $lintCode }
    }
}

# 10) 前端：移动端 UI
if (Test-Path ./crates/axon-mobile/ui/package.json) {
    Invoke-Gate 'mobile ui: npm ci + build' {
        npm --prefix crates/axon-mobile/ui ci 2>&1 | Select-Object -Last 6
        if ($LASTEXITCODE -ne 0) { return }
        npm --prefix crates/axon-mobile/ui run build 2>&1 | Select-Object -Last 8
    }
    Invoke-Gate 'mobile ui: lint + test' {
        npm --prefix crates/axon-mobile/ui run lint 2>&1 | Select-Object -Last 20
        $lintCode = $LASTEXITCODE
        npm --prefix crates/axon-mobile/ui test 2>&1 | Select-Object -Last 25
        if ($lintCode -ne 0) { $global:LASTEXITCODE = $lintCode }
    }
}

# 11) UI 契约门禁
Invoke-Gate 'verify_ui_contract' {
    if (Test-Path ./tools/verify_ui_contract.py) { & python ./tools/verify_ui_contract.py }
    elseif (Test-Path ./tools/verify-ui-contract.ps1) { & pwsh -NoProfile -File ./tools/verify-ui-contract.ps1 }
    else { Write-Host '未找到 UI 契约门禁实现'; $global:LASTEXITCODE = 1 }
}

# 11b) Provider 调用契约门禁：等待有界、溢出不重试、超时可归因、静态契约
Invoke-Gate 'verify-provider-contract.ps1' { & pwsh -NoProfile -File ./tools/verify-provider-contract.ps1 }# 11c) 多会话并发性能门禁：会话清单延迟与重启后延迟回退（重启恢复时长在审计环节单独测）
Invoke-Gate 'verify-multisession-perf.ps1' { & pwsh -NoProfile -File ./tools/verify-multisession-perf.ps1 -SkipRestart }
# 11d) 启动收敛幂等门禁（D5）：同一线程不得被重复收口，收敛记录必须带 reason
Invoke-Gate 'verify-startup-convergence.ps1' { & pwsh -NoProfile -File ./tools/verify-startup-convergence.ps1 }

# 11e) provider 基线对比（D3）：与冻结基线比较，越过声噪即判回归
Invoke-Gate 'baseline-provider compare' { & pwsh -NoProfile -File ./tools/baseline-provider.ps1 -Compare tools/provider-baseline.json }

# 12) 性能契约门禁：它自己会 cargo test 跑基准，必须隔离
Invoke-Gate 'verify_performance.py --allow-incomplete' {
    Invoke-Isolated {
        if (Test-Path ./tools/verify_performance.py) { & python ./tools/verify_performance.py --allow-incomplete }
        else { Write-Host '未找到 tools/verify_performance.py'; $global:LASTEXITCODE = 1 }
    }
}

# 13) 真实环境守卫：门禁跑完后真实 daemon 必须仍是同一个进程且存活
$realDaemonPidAfter = Get-RealDaemonPid
$realDaemonAlive = $realDaemonPidAfter -gt 0 -and $null -ne (Get-Process -Id $realDaemonPidAfter -ErrorAction SilentlyContinue)
$daemonGuardOk = ($realDaemonPidBefore -eq 0) -or ($realDaemonPidAfter -eq $realDaemonPidBefore -and $realDaemonAlive)
Write-Host "`n===== [GATE] 真实 daemon 存活守卫 =====" -ForegroundColor Cyan
Write-Host "  开工前 PID=$realDaemonPidBefore  收工时 PID=$realDaemonPidAfter  存活=$realDaemonAlive"
if ($daemonGuardOk) {
    Write-Host "===== [GATE] 真实 daemon 存活守卫 -> PASS =====" -ForegroundColor Green
    $results.Add([pscustomobject]@{ Gate = 'real daemon survival guard'; Status = 'PASS'; Seconds = 0 })
} else {
    Write-Host "===== [GATE] 真实 daemon 存活守卫 -> FAIL（门禁波及了真实运行态）=====" -ForegroundColor Red
    $results.Add([pscustomobject]@{ Gate = 'real daemon survival guard'; Status = 'FAIL(daemon)'; Seconds = 0 })
}

Write-Host "`n===== 门禁汇总 =====" -ForegroundColor Cyan
Write-Host "[gate] 隔离舞台：$stageRoot（测试与性能测量均在此运行）" -ForegroundColor Cyan
$results | Format-Table -AutoSize | Out-String | Write-Host
$failed = @($results | Where-Object { $_.Status -ne 'PASS' })
if ($failed.Count -eq 0 -and -not $KeepStage) {
    Write-Host 'ALL GATES PASSED' -ForegroundColor Green
    Remove-Item $stageRoot -Recurse -Force -ErrorAction SilentlyContinue
    exit 0
}
if ($failed.Count -eq 0) {
    Write-Host 'ALL GATES PASSED' -ForegroundColor Green
    Write-Host "[gate] 按 -KeepStage 保留隔离舞台：$stageRoot" -ForegroundColor Yellow
    exit 0
}
Write-Host ("FAILED GATES: " + (($failed | ForEach-Object { $_.Gate }) -join '; ')) -ForegroundColor Red
Write-Host "[gate] 失败时保留隔离舞台以便取证：$stageRoot" -ForegroundColor Yellow
exit 1
