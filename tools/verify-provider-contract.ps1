# Provider 调用契约门禁：把「有界调用」的四条不变量做成可执行检查。
#
# 只读本机运行态遥测与仓库静态事实，不发起 provider 请求，也不打开运行态库。
#
# 四条断言：
#   1. 等待有界：日志里没有任何一次 provider 交换超过 300000ms；
#   2. 溢出不重试：同一 session+turn 上，上下文溢出错误最多出现一次；
#   3. 超时可归因：所有超时结论都带阶段名（阶段=...）；
#   4. 静态契约：等待上限常量必须是 300000ms，且不存在按 message 文本决定重试的实现。
[CmdletBinding()]
param(
    # 运行态数据根；缺省取当前用户 AXON 运行态。
    [string]$DataRoot = (Join-Path $env:USERPROFILE '.axon\data'),
    # 回看天数。
    [int]$Days = 2,
    # 仓库根；缺省取脚本上一级。
    [string]$RepoRoot = (Split-Path -Parent $PSScriptRoot)
)

$ErrorActionPreference = 'Stop'
$failures = [System.Collections.Generic.List[string]]::new()
$checked = 0

# ---------- 断言 1：等待有界 ----------
$maxWaitMs = 300000
$logDir = Join-Path $DataRoot 'logs'
# 判定窗口从当前 daemon 启动时刻算起：改造前留下的慢交换属于历史故障，
# 不能被当成改造后的回归，也不能被历史噪声掩盖新回归。
$pidFile = Join-Path $DataRoot 'daemon.pid'
$cutoff = if (Test-Path $pidFile) {
    (Get-Item $pidFile).LastWriteTime
} else {
    (Get-Date).AddDays(-$Days)
}
$slowExchanges = @()
if (Test-Path $logDir) {
    Get-ChildItem $logDir -File -Filter 'axon-*.log' | ForEach-Object {
        foreach ($line in [System.IO.File]::ReadLines($_.FullName)) {
            if ($line.Length -lt 22) { continue }
            $stamp = $line.Substring(1, 19)
            $parsed = [datetimeoffset]::MinValue
            if (-not [datetimeoffset]::TryParse($stamp, [ref]$parsed)) { continue }
            if ($parsed.LocalDateTime -lt $cutoff) { continue }
            if ($line -match 'provider 交换耗时异常: .*ms=(\d+)') {
                $ms = [int64]$Matches[1]
                if ($ms -gt $maxWaitMs) { $slowExchanges += $line }
            }
        }
    }
}
$checked++
if ($slowExchanges.Count -gt 0) {
    $failures.Add(("断言1 失败：{0} 次 provider 交换超过 {1}ms" -f $slowExchanges.Count, $maxWaitMs))
} else {
    Write-Host "[provider-contract] 断言1 等待有界：PASS"
}

# ---------- 断言 2：溢出不重试 ----------
$overflowHits = @{}
$repeatOverflow = @()
if (Test-Path $logDir) {
    Get-ChildItem $logDir -File -Filter 'axon-*.log' | ForEach-Object {
        foreach ($line in [System.IO.File]::ReadLines($_.FullName)) {
            if ($line -notmatch 'context_window_exceeded|RequestTooLarge|request_too_large') { continue }
            if ($line -match 'session=([0-9A-Z]+), turn=(\d+)') {
                $key = "$($Matches[1])/$($Matches[2])"
                $overflowHits[$key] = 1 + ($(if ($overflowHits.ContainsKey($key)) { $overflowHits[$key] } else { 0 }))
                if ($overflowHits[$key] -gt 1) { $repeatOverflow += $key }
            }
        }
    }
}
$checked++
if ($repeatOverflow.Count -gt 0) {
    $failures.Add(("断言2 失败：同一 turn 出现重复溢出尝试：{0}" -f (($repeatOverflow | Select-Object -Unique) -join ', ')))
} else {
    Write-Host "[provider-contract] 断言2 溢出不重试：PASS"
}

# ---------- 断言 3：超时可归因 ----------
$timeoutsWithoutPhase = 0
if (Test-Path $logDir) {
    Get-ChildItem $logDir -File -Filter 'axon-*.log' | ForEach-Object {
        foreach ($line in [System.IO.File]::ReadLines($_.FullName)) {
            if ($line -notmatch 'failure_kind=Timeout|provider streaming timeout|MESSAGES_IDLE') { continue }
            if ($line -notmatch '阶段=') { $timeoutsWithoutPhase++ }
        }
    }
}
$checked++
if ($timeoutsWithoutPhase -gt 0) {
    $failures.Add(("断言3 失败：{0} 条超时结论缺少阶段名" -f $timeoutsWithoutPhase))
} else {
    Write-Host "[provider-contract] 断言3 超时可归因：PASS"
}

# ---------- 断言 4：静态契约 ----------
$limitsFile = Join-Path $RepoRoot 'crates\axon-provider-transport\src\runtime_limits.rs'
if (-not (Test-Path $limitsFile)) {
    $failures.Add('断言4 失败：找不到 runtime_limits.rs')
} else {
    $limits = Get-Content $limitsFile -Raw
    if ($limits -notmatch 'PROVIDER_STREAM_IDLE_TIMEOUT_MS:\s*u64\s*=\s*300_000') {
        $failures.Add('断言4 失败：等待上限常量不再是 300000ms')
    }
    # 分类器不得再按 message 文本决定是否重试：只允许在 code 归一化处读 message。
    $runnerDir = Join-Path $RepoRoot 'crates\axon-agent-runtime\src\provider'
    $textRouting = Get-ChildItem $runnerDir -File -Filter '*retry*.rs' -ErrorAction SilentlyContinue |
        ForEach-Object { Select-String -Path $_.FullName -Pattern 'message\.contains\(' -SimpleMatch } |
        Where-Object { $_ }
    if ($textRouting) {
        $failures.Add('断言4 失败：重试路径仍按 message 文本判定')
    }
}
$checked++
Write-Host "[provider-contract] 断言4 静态契约：$(if ($failures | Where-Object { $_ -like '断言4*' }) { 'FAIL' } else { 'PASS' })"

# ---------- 汇总 ----------
if ($failures.Count -gt 0) {
    Write-Host "===== provider 契约门禁：FAIL（$($failures.Count) 项） =====" -ForegroundColor Red
    $failures | ForEach-Object { Write-Host " - $_" -ForegroundColor Red }
    exit 1
}
Write-Host "===== provider 契约门禁：PASS（$checked 项断言） =====" -ForegroundColor Green
exit 0
