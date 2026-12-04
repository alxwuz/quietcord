<#
.SYNOPSIS
  Repeatable idle benchmark: start quietcord, wait for READY, let it settle,
  then sample memory, CPU and context switches. Prints a BENCHMARKS.md row.

.EXAMPLE
  cargo build --release
  .\bench\bench.ps1 -Label "M1 idle" -Append
#>
param(
    [string]$Exe = "$PSScriptRoot\..\target\release\quietcord.exe",
    [string]$Label = "idle",
    [int]$SettleSeconds = 30,
    [int]$SampleSeconds = 120,
    [string]$Screenshot = '',
    [switch]$Append
)
$ErrorActionPreference = 'Stop'
if (-not (Test-Path $Exe)) { throw "Build first: cargo build --release ($Exe not found)" }

$log = New-TemporaryFile
$p = Start-Process $Exe -PassThru -NoNewWindow -RedirectStandardOutput $log
try {
    $deadline = (Get-Date).AddSeconds(60)
    while (-not (Select-String -Path $log -Pattern '^READY' -Quiet)) {
        if ($p.HasExited) { throw "quietcord exited (code $($p.ExitCode)); is a token stored? Run: quietcord qr" }
        if ((Get-Date) -gt $deadline) { throw 'no READY within 60 s' }
        Start-Sleep -Milliseconds 250
    }
    $ready = (Select-String -Path $log -Pattern '^READY').Line
    Start-Sleep -Seconds $SettleSeconds
    if ($Screenshot) {
        Add-Type -AssemblyName System.Windows.Forms, System.Drawing
        $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
        $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
        [System.Drawing.Graphics]::FromImage($bmp).CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
        $bmp.Save($Screenshot); $bmp.Dispose()
    }

    $p.Refresh(); $cpu0 = $p.TotalProcessorTime
    # Context switches/s of all quietcord threads, averaged over the window.
    # This doubles as the sampling wait. Counter names are English-only.
    $n = [math]::Max(1, [int]($SampleSeconds / 5))
    # The PDH wildcard "Thread(<name>/*)" also matched other processes' threads on CI,
    # so sample all threads and keep only ours by counter path.
    $mine = { $_.Status -eq 0 -and $_.Path -like "*thread($($p.ProcessName)/*" }
    $cs = @(Get-Counter -Counter "\Thread(*)\Context Switches/sec" -SampleInterval 5 -MaxSamples ($n + 1) -ErrorAction SilentlyContinue)
    # First sample is not a rate yet; threads that exit mid-sample report an invalid status.
    $tot = @($cs | Select-Object -Skip 1 | ForEach-Object {
        ($_.CounterSamples | Where-Object $mine | Measure-Object CookedValue -Sum).Sum })
    $ctx = if ($tot.Count) { ($tot | Sort-Object)[[int]($tot.Count / 2)] } else { -1 }  # median
    $cs[-1].CounterSamples | Where-Object $mine | ForEach-Object { Write-Host ("  {0} = {1:N1}/s" -f $_.Path, $_.CookedValue) }
    $p.Refresh(); $cpu1 = $p.TotalProcessorTime

    $cpuPct = ($cpu1 - $cpu0).TotalSeconds / ($n * 5) * 100
    $row = '| {0} | {1} | {2:N1} | {3:N1} | {4:N1} | {5:N3} | {6:N2} | {7} | {8} |' -f `
        (Get-Date -Format 'yyyy-MM-dd'), $Label,
        ($p.WorkingSet64 / 1MB), ($p.PrivateMemorySize64 / 1MB), ($p.PeakWorkingSet64 / 1MB),
        $cpuPct, $ctx, $p.Threads.Count, ($ready -replace '^READY: ', '' -replace '\|', '/')
    @{ ws_mb = $p.WorkingSet64 / 1MB; cpu_pct = $cpuPct; ctx_per_s = $ctx } |
        ConvertTo-Json | Set-Content "$PSScriptRoot\..\bench.json"
    Write-Output $row
    if ($Append) { Add-Content -Path "$PSScriptRoot\..\BENCHMARKS.md" -Value $row }
}
finally {
    if (-not $p.HasExited) { Stop-Process -Id $p.Id }
    Remove-Item $log -ErrorAction SilentlyContinue
}
