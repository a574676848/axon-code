# 多会话并发向性能门禁。
#
# 为什么单独一条：既有性能门禁只覆盖单会话的存储与首屏，多会话并发下的
# 会话清单延迟与「崩溃重启恢复时长」没有被任何门禁量化。
#
# 只读本机运行态，不发起 provider 请求：
#   1. 会话清单延迟：连续多次 `axon sessions list`，取 p50/p95；
#   2. 重启恢复时长：停 daemon 再起，计时到 ipcOk=true（含启动收敛与在途重排）；
#   3. 恢复期间的补偿开销：重启后立刻再测一次会话清单，与重启前对比。
[CmdletBinding()]
param(
    [string]$Repo = 'E:\zbg\axon-code',
    # 会话清单采样次数。
    [int]$Samples = 7,
    # 会话清单 p95 上限（毫秒）。
    [int]$ListP95LimitMs = 500,
    # 重启恢复到 ipcOk 的上限（毫秒）。
    [int]$RestartLimitMs = 30000,
    # 跳过重启段：门禁链里跑时用，避免重启真实 daemon 打断存活守卫；
    # 重启恢复时长只在审计环节单独测量并登记。
    [switch]$SkipRestart
)

$ErrorActionPreference = 'Stop'
Set-Location $Repo
$failures = [System.Collections.Generic.List[string]]::new()

function Measure-SessionsList {
    param([int]$Times)
    $values = [System.Collections.Generic.List[double]]::new()
    for ($i = 0; $i -lt $Times; $i++) {
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        & axon sessions list 2>&1 | Out-Null
        $sw.Stop()
        $values.Add($sw.Elapsed.TotalMilliseconds)
    }
    $sorted = $values | Sort-Object
    $p50 = $sorted[[int][math]::Floor(($sorted.Count - 1) * 0.5)]
    $p95 = $sorted[[int][math]::Ceiling(($sorted.Count - 1) * 0.95)]
    [pscustomobject]@{ p50 = [math]::Round($p50, 1); p95 = [math]::Round($p95, 1); max = [math]::Round($sorted[-1], 1) }
}

Write-Host '[multisession] 采样重启前的会话清单延迟'
$before = Measure-SessionsList -Times $Samples
Write-Host ("  重启前 sessions list: p50={0}ms p95={1}ms max={2}ms" -f $before.p50, $before.p95, $before.max)
if ($before.p95 -gt $ListP95LimitMs) {
    $failures.Add(("会话清单 p95 {0}ms 超过上限 {1}ms" -f $before.p95, $ListP95LimitMs))
}

if ($SkipRestart) {
    Write-Host '[multisession] 跳过重启段（门禁链模式）'
} else {
    Write-Host '[multisession] 计时重启恢复'
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    & axon daemon restart 2>&1 | Out-Null
    $deadline = (Get-Date).AddMilliseconds($RestartLimitMs)
    $ok = $false
    while ((Get-Date) -lt $deadline) {
        $status = & axon daemon status 2>&1 | Out-String
        if ($status -match '"ipcOk":true') { $ok = $true; break }
    }
    $sw.Stop()
    $restartMs = [math]::Round($sw.Elapsed.TotalMilliseconds, 1)
    Write-Host ("  重启恢复到 ipcOk: {0}ms" -f $restartMs)
    if (-not $ok) { $failures.Add("重启后在 ${RestartLimitMs}ms 内未恢复 ipcOk") }
}

Write-Host '[multisession] 采样重启后的会话清单延迟'
$after = Measure-SessionsList -Times $Samples
Write-Host ("  重启后 sessions list: p50={0}ms p95={1}ms max={2}ms" -f $after.p50, $after.p95, $after.max)
if ($after.p95 -gt $ListP95LimitMs) {
    $failures.Add(("重启后会话清单 p95 {0}ms 超过上限 {1}ms" -f $after.p95, $ListP95LimitMs))
}
# 重启后的补偿开销：恢复阶段不应该把清单读拖慢一倍以上。
if ($before.p95 -gt 0 -and $after.p95 -gt ($before.p95 * 2)) {
    $failures.Add(("重启后清单延迟相对重启前翻倍：{0}ms -> {1}ms" -f $before.p95, $after.p95))
}

if ($failures.Count -gt 0) {
    Write-Host "===== 多会话并发性能门禁：FAIL =====" -ForegroundColor Red
    $failures | ForEach-Object { Write-Host " - $_" -ForegroundColor Red }
    exit 1
}
Write-Host "===== 多会话并发性能门禁：PASS =====" -ForegroundColor Green
exit 0
