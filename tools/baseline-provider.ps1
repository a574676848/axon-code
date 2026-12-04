# Provider 与运行时性能基线：采集与对比。
#
# 采集与「有界调用 / 上下文预算」改造相关的七项读数，冻结成仓内基线文件，
# 改造后逐项对比，任一越过回归比例与噪声下限即判失败。
#
# 数据来源全部是本机已有的运行态遥测，不需要发起新的 provider 请求：
#   provider 延迟与成功率  data/channel-metrics/*.jsonl
#   请求体积              data/logs/axon-*.log 中的报文省略字节数
#   端到端与工具占比      data/logs/axon-*.log 中的 turn 阶段汇总
#   常驻内存与 CPU        data/resource-metrics/*.jsonl
#   会话读写耗时          data/thread-io-metrics/*.jsonl
#   窗口轮转次数          data/logs/axon-*.log
#
# 存储与 CLI 首屏类门禁另有 tools/verify_performance.py 负责，两者不重叠。
[CmdletBinding()]
param(
    # 运行态数据根；缺省取当前用户的 AXON 运行态。
    [string]$DataRoot = (Join-Path $env:USERPROFILE '.axon\data'),
    # 回看天数。
    [int]$Days = 7,
    # 基线输出路径；相对路径按仓库根解析。
    [string]$Out = 'tools/provider-baseline.json',
    # 对比模式：给出基线文件后只做对比，不覆盖基线。
    [string]$Compare = '',
    # 回归比例与噪声下限，默认与 verify_performance.py 口径一致。
    [double]$Ratio = 1.05
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not [System.IO.Path]::IsPathRooted($Out)) { $Out = Join-Path $repoRoot $Out }

# 噪声下限：读数本身波动大于该值时，单次差异不判回归。
$NoiseFloor = @{
    provider_request_p50_ms = 500
    provider_request_p95_ms = 500
    request_body_bytes_p95 = 262144
    turn_total_ms_p95       = 200
    rss_bytes_max           = 67108864
    cpu_percent_p95         = 5.0
    session_io_p95_ms       = 20
}

function Get-Percentile {
    param([double[]]$Values, [double]$Percentile)
    if ($Values.Count -eq 0) { return $null }
    $sorted = $Values | Sort-Object
    if ($sorted.Count -eq 1) { return [double]$sorted[0] }
    $rank = ($sorted.Count - 1) * $Percentile
    $low = [int][Math]::Floor($rank)
    $high = [int][Math]::Ceiling($rank)
    if ($low -eq $high) { return [double]$sorted[$low] }
    $weight = $rank - $low
    return [double]$sorted[$low] * (1 - $weight) + [double]$sorted[$high] * $weight
}

function Read-JsonlSamples {
    param([string]$Directory, [string]$Pattern, [int]$Days)
    if (-not (Test-Path $Directory)) { return @() }
    $cutoff = [DateTimeOffset]::UtcNow.AddDays(-$Days).ToUnixTimeMilliseconds()
    $rows = [System.Collections.Generic.List[object]]::new()
    Get-ChildItem $Directory -File -Filter $Pattern -ErrorAction SilentlyContinue | ForEach-Object {
        foreach ($line in [System.IO.File]::ReadLines($_.FullName)) {
            if ([string]::IsNullOrWhiteSpace($line)) { continue }
            try { $row = $line | ConvertFrom-Json } catch { continue }
            if ($null -ne $row.timestamp_ms -and $row.timestamp_ms -lt $cutoff) { continue }
            if ($null -ne $row.sampledAtMs -and $row.sampledAtMs -lt $cutoff) { continue }
            if ($null -ne $row.sampled_at_ms -and $row.sampled_at_ms -lt $cutoff) { continue }
            $rows.Add($row)
        }
    }
    return $rows
}

function Get-LogLines {
    param([string]$LogDirectory, [int]$Days)
    if (-not (Test-Path $LogDirectory)) { return @() }
    $cutoff = [DateTimeOffset]::UtcNow.AddDays(-$Days)
    $lines = [System.Collections.Generic.List[string]]::new()
    Get-ChildItem $LogDirectory -File -Filter 'axon-*.log' -ErrorAction SilentlyContinue | ForEach-Object {
        foreach ($line in [System.IO.File]::ReadLines($_.FullName)) {
            if ($line.Length -lt 22) { continue }
            $stamp = $line.Substring(1, 19)
            $parsed = [DateTimeOffset]::MinValue
            if (-not [DateTimeOffset]::TryParse($stamp, [ref]$parsed)) { continue }
            if ($parsed -lt $cutoff) { continue }
            $lines.Add($line)
        }
    }
    return $lines
}

$logDir = Join-Path $DataRoot 'logs'
$logLines = Get-LogLines -LogDirectory $logDir -Days $Days

# provider 延迟：按渠道聚合请求级样本。
$channelRows = Read-JsonlSamples -Directory (Join-Path $DataRoot 'channel-metrics') -Pattern 'samples-*.jsonl' -Days $Days
$providerSamples = @{}
foreach ($row in $channelRows) {
    if ($null -eq $row.channel_key) { continue }
    if ($row.event_type -eq 'connection') { continue }
    $latency = [double]$row.latency_ms
    if ($latency -le 0) { continue }
    if (-not $providerSamples.ContainsKey($row.channel_key)) {
        $providerSamples[$row.channel_key] = [System.Collections.Generic.List[double]]::new()
    }
    $providerSamples[$row.channel_key].Add($latency)
}

# 请求体积：日志里被省略的报文字节数。
$bodySizes = [System.Collections.Generic.List[double]]::new()
$turnTotals = [System.Collections.Generic.List[double]]::new()
$turnProvider = [System.Collections.Generic.List[double]]::new()
$rolloverCount = 0
foreach ($line in $logLines) {
    if ($line -match 'Axon 报文中间省略 (\d+) 字节') { $bodySizes.Add([double]$Matches[1]) }
    if ($line -match 'total_ms=(\d+), provider_rounds=(\d+), provider_ms=(\d+)') {
        $turnTotals.Add([double]$Matches[1])
        $rounds = [double]$Matches[2]
        if ($rounds -gt 0) { $turnProvider.Add([double]$Matches[3] / $rounds) }
    }
    if ($line -match '窗口轮转|窗口已耗尽|rollover') { $rolloverCount++ }
}

# 运行时：内存与 CPU。
$resourceRows = Read-JsonlSamples -Directory (Join-Path $DataRoot 'resource-metrics') -Pattern 'samples-*.jsonl' -Days $Days
$rssValues = @($resourceRows | Where-Object { $null -ne $_.rssBytes } | ForEach-Object { [double]$_.rssBytes })
$cpuValues = @($resourceRows | Where-Object { $null -ne $_.cpuPercent } | ForEach-Object { [double]$_.cpuPercent })

# 会话读写耗时。
$ioRows = Read-JsonlSamples -Directory (Join-Path $DataRoot 'thread-io-metrics') -Pattern 'samples-*.jsonl' -Days $Days
$ioValues = @($ioRows | Where-Object { $null -ne $_.durationMs } | ForEach-Object { [double]$_.durationMs })

$allProvider = @($providerSamples.Values | ForEach-Object { $_.ToArray() })

$metrics = [ordered]@{
    provider_request_p50_ms = Get-Percentile -Values $allProvider -Percentile 0.50
    provider_request_p95_ms = Get-Percentile -Values $allProvider -Percentile 0.95
    request_body_bytes_p95  = Get-Percentile -Values $bodySizes.ToArray() -Percentile 0.95
    turn_total_ms_p95       = Get-Percentile -Values $turnTotals.ToArray() -Percentile 0.95
    turn_provider_ms_p95    = Get-Percentile -Values $turnProvider.ToArray() -Percentile 0.95
    rss_bytes_max           = if ($rssValues.Count -gt 0) { ($rssValues | Measure-Object -Maximum).Maximum } else { $null }
    cpu_percent_p95         = Get-Percentile -Values $cpuValues -Percentile 0.95
    session_io_p95_ms       = Get-Percentile -Values $ioValues -Percentile 0.95
    rollover_events         = $rolloverCount
}

$sampleCounts = [ordered]@{
    provider_requests = $allProvider.Count
    body_sizes        = $bodySizes.Count
    turn_summaries    = $turnTotals.Count
    resource_samples  = $rssValues.Count
    io_samples        = $ioValues.Count
}

$channels = [ordered]@{}
foreach ($key in ($providerSamples.Keys | Sort-Object)) {
    $values = $providerSamples[$key].ToArray()
    $channels[$key] = [ordered]@{
        samples = $values.Count
        p50_ms  = Get-Percentile -Values $values -Percentile 0.50
        p95_ms  = Get-Percentile -Values $values -Percentile 0.95
        max_ms  = ($values | Measure-Object -Maximum).Maximum
    }
}

$result = [ordered]@{
    capturedAt = (Get-Date).ToString('yyyy-MM-ddTHH:mm:sszzz')
    commit     = (git -C $repoRoot rev-parse --short HEAD 2>$null)
    windowDays = $Days
    metrics    = $metrics
    samples    = $sampleCounts
    channels   = $channels
}

if ($Compare -ne '') {
    $baselinePath = if ([System.IO.Path]::IsPathRooted($Compare)) { $Compare } else { Join-Path $repoRoot $Compare }
    if (-not (Test-Path $baselinePath)) { throw "基线文件不存在：$baselinePath" }
    $baseline = Get-Content $baselinePath -Raw | ConvertFrom-Json
    $failures = [System.Collections.Generic.List[string]]::new()
    foreach ($name in $baseline.metrics.PSObject.Properties.Name) {
        $old = [double]$baseline.metrics.$name
        $new = [double]$result.metrics[$name]
        if ($name -eq 'rollover_events') {
            if ($new -lt $old) { $failures.Add("$name 下降：$old -> $new") }
            continue
        }
        $floor = if ($NoiseFloor.ContainsKey($name)) { $NoiseFloor[$name] } else { 0 }
        $grew = $new - $old
        if ($old -gt 0 -and ($new / $old) -gt $Ratio -and $grew -gt $floor) {
            $failures.Add(("{0} 回归：{1:N2} -> {2:N2}（比例 {3:N2}，增量 {4:N2}）" -f $name, $old, $new, ($new / $old), $grew))
        }
    }
    $result | ConvertTo-Json -Depth 6
    if ($failures.Count -gt 0) {
        Write-Host '===== 性能基线对比：FAIL =====' -ForegroundColor Red
        $failures | ForEach-Object { Write-Host " - $_" -ForegroundColor Red }
        exit 1
    }
    Write-Host '===== 性能基线对比：PASS =====' -ForegroundColor Green
    exit 0
}

$json = $result | ConvertTo-Json -Depth 6
[System.IO.File]::WriteAllText($Out, $json, [System.Text.UTF8Encoding]::new($false))
Write-Host "基线已写入：$Out"
$json
