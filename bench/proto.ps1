<#
.SYNOPSIS
  UI bake-off measurements for one prototype exe: idle (focused / unfocused composer),
  scroll test, screenshot of the text-shaping line. Writes out\<name>.json and out\<name>-*.png.
  Numbers from CI are PROVISIONAL: no GPU, shared VM.
#>
param([Parameter(Mandatory)][string]$Exe, [Parameter(Mandatory)][string]$Name, [int]$IdleSeconds = 30)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
New-Item -ItemType Directory -Force out | Out-Null
$exeSize = (Get-Item $Exe).Length / 1MB

function Start-Proto([string[]]$a) {
    $log = New-TemporaryFile
    $p = Start-Process $Exe -ArgumentList $a -PassThru -RedirectStandardOutput $log
    $deadline = (Get-Date).AddSeconds(30)
    while ($true) {
        $p.Refresh()
        if ($p.HasExited) { throw "$Name exited early (code $($p.ExitCode))" }
        if ($p.MainWindowHandle -ne 0) { break }
        if ((Get-Date) -gt $deadline) { throw "$Name never created a window" }
        Start-Sleep -Milliseconds 200
    }
    [pscustomobject]@{ P = $p; Log = $log }
}
function Shot([string]$file) {
    $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
    [System.Drawing.Graphics]::FromImage($bmp).CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
    $bmp.Save($file); $bmp.Dispose()
}
function Stop-Proto($h) {
    $null = $h.P.CloseMainWindow()
    if (-not $h.P.WaitForExit(10000)) { Stop-Process -Id $h.P.Id }
    $m = Get-Content $h.Log | Select-String '^FRAMES: (\d+)'
    Remove-Item $h.Log -ErrorAction SilentlyContinue
    if ($m) { [int]$m.Matches[0].Groups[1].Value } else { $null }  # null: prototype has no frame counter
}
function Ctx($p, [int]$seconds) {
    $mine = { $_.Status -eq 0 -and $_.Path -like "*thread($($p.ProcessName)/*" }
    $n = [math]::Max(1, [int]($seconds / 5))
    $cs = @(Get-Counter -Counter "\Thread(*)\Context Switches/sec" -SampleInterval 5 -MaxSamples ($n + 1) -ErrorAction SilentlyContinue)
    $tot = @($cs | Select-Object -Skip 1 | ForEach-Object { ($_.CounterSamples | Where-Object $mine | Measure-Object CookedValue -Sum).Sum })
    if ($tot.Count) { ($tot | Sort-Object)[[int]($tot.Count / 2)] } else { -1 }
}

$result = [ordered]@{ name = $Name; exe_mb = [math]::Round($exeSize, 2) }
foreach ($mode in @('focused', 'unfocused')) {
    $h = Start-Proto @($(if ($mode -eq 'unfocused') { '--unfocused' }))
    Start-Sleep -Seconds 10   # settle: startup layout, first paints
    $h.P.Refresh(); $cpu0 = $h.P.TotalProcessorTime
    $ctx = Ctx $h.P $IdleSeconds
    $h.P.Refresh(); $cpu1 = $h.P.TotalProcessorTime
    $result["idle_$mode"] = [ordered]@{
        ws_mb = [math]::Round($h.P.WorkingSet64 / 1MB, 1); private_mb = [math]::Round($h.P.PrivateMemorySize64 / 1MB, 1)
        cpu_pct = [math]::Round(($cpu1 - $cpu0).TotalSeconds / $IdleSeconds * 100, 3)
        ctx_per_s = [math]::Round($ctx, 2); threads = $h.P.Threads.Count
    }
    if ($mode -eq 'focused') { Shot "out\$Name-idle.png" }
    $result["idle_$mode"].frames_total = Stop-Proto $h
}
$h = Start-Proto @('--scroll-test')
$h.P.Refresh(); $cpu0 = $h.P.TotalProcessorTime
Start-Sleep -Seconds 5; Shot "out\$Name-scrolling.png"; Start-Sleep -Milliseconds 500
$h.P.Refresh(); $cpu1 = $h.P.TotalProcessorTime
$result.scroll_cpu_pct = [math]::Round(($cpu1 - $cpu0).TotalSeconds / 5.5 * 100, 1)
$result.scroll_peak_ws_mb = [math]::Round($h.P.PeakWorkingSet64 / 1MB, 1)
$null = Stop-Proto $h
$result | ConvertTo-Json -Depth 4 | Tee-Object "out\$Name.json"
