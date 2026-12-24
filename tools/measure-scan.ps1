# Times a scan of a whole drive and how long other programs wait to write to it meanwhile.
# Run it once in a normal terminal and once as administrator, because the two read the drive differently.
# `ProbeFolder` has to be on the drive that is scanned.
param([string]$Drive = 'C:\', [string]$ProbeFolder = $env:TEMP, [string]$Bt = "$PSScriptRoot\..\target\release\bt.exe")

$probe = Join-Path $ProbeFolder "blood-tree-probe-$([guid]::NewGuid()).txt"
$start = [Diagnostics.ProcessStartInfo]::new($Bt)
$Drive, '-n', '1' | ForEach-Object { $start.ArgumentList.Add($_) }
$start.RedirectStandardOutput = $true
$scan = [Diagnostics.Stopwatch]::StartNew()
$process = [Diagnostics.Process]::Start($start)
$output = $process.StandardOutput.ReadToEndAsync()
$waits = while (-not $process.HasExited) {
    $write = [Diagnostics.Stopwatch]::StartNew()
    [IO.File]::WriteAllText($probe, 'x')
    $write.Elapsed.TotalMilliseconds
    Start-Sleep -Milliseconds 15
}
Remove-Item $probe -ErrorAction Ignore
if ($process.ExitCode -ne 0) { exit $process.ExitCode }
$worst = ($waits | Measure-Object -Maximum).Maximum
$total = ($output.Result -split "`n" | Select-String ' files ' | Select-Object -First 1).Line
'{0}: {1:n1} s, longest wait for a small write {2:n0} ms' -f $Drive, $scan.Elapsed.TotalSeconds, $worst
$total
if ($worst -gt 250) { Write-Warning 'The scan holds up other programs.'; exit 1 }
