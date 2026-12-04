# 启动收敛的幂等门禁（D5）。
#
# 判据：日志里同一个 thread 不得被「启动收敛」重复收口；收敛记录必须带 reason。
# 只读日志，不重启 daemon（重启恢复时长由审计环节单独测量）。
[CmdletBinding()]
param(
    [string]$DataRoot = (Join-Path $env:USERPROFILE '.axon\data'),
    [int]$Days = 2
)

$ErrorActionPreference = 'Stop'
$logDir = Join-Path $DataRoot 'logs'
if (-not (Test-Path $logDir)) {
    Write-Host '[startup-convergence] 无日志目录，跳过'; exit 0
}

$hit = @{}
$total = 0
$missingReason = 0
$cutoff = (Get-Date).AddDays(-$Days)
Get-ChildItem $logDir -File -Filter 'axon-*.log' | ForEach-Object {
    foreach ($line in [System.IO.File]::ReadLines($_.FullName)) {
        if ($line -notmatch '启动收敛') { continue }
        if ($line.Length -lt 22) { continue }
        $parsed = [datetimeoffset]::MinValue
        if (-not [datetimeoffset]::TryParse($line.Substring(1, 19), [ref]$parsed)) { continue }
        if ($parsed.LocalDateTime -lt $cutoff) { continue }
        $total++
        if ($line -notmatch 'reason=') { $missingReason++ }
        if ($line -match 'thread ([0-9a-fA-F-]{36})') {
            $key = $Matches[1]
            $hit[$key] = 1 + ($(if ($hit.ContainsKey($key)) { $hit[$key] } else { 0 }))
        }
    }
}

$repeat = @($hit.GetEnumerator() | Where-Object { $_.Value -gt 1 } | ForEach-Object { $_.Key })
$failures = @()
if ($repeat.Count -gt 0) { $failures += "同一线程被重复收口：$($repeat -join ', ')" }
if ($missingReason -gt 0) { $failures += "$missingReason 条收敛记录缺少 reason" }

Write-Host ("[startup-convergence] 收敛记录 {0} 条，重复线程 {1} 个，缺 reason {2} 条" -f $total, $repeat.Count, $missingReason)
if ($failures.Count -gt 0) {
    Write-Host '===== 启动收敛幂等门禁：FAIL =====' -ForegroundColor Red
    $failures | ForEach-Object { Write-Host " - $_" -ForegroundColor Red }
    exit 1
}
Write-Host '===== 启动收敛幂等门禁：PASS =====' -ForegroundColor Green
exit 0
