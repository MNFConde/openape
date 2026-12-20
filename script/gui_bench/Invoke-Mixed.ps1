# Run prebuilt Windows prototypes sequentially, rotating the leading framework.
[CmdletBinding()]
param(
    [string]$Target = 'x86_64-pc-windows-gnu',
    [ValidateRange(1,3)][int]$Rounds = 3,
    [string]$OutputDirectory = ''
)
$ErrorActionPreference = 'Stop'
$root = (Get-Item -LiteralPath $PSScriptRoot).Parent.Parent.FullName
if (!$OutputDirectory) { $OutputDirectory = Join-Path $root 'tmp\gui-mixed' }
$bin = Join-Path $root 'tmp\gui-target'
if ($Target) { $bin = Join-Path $bin $Target }
$names = @{egui='eguisp-prototype';gpui='openape-gsp-spike'}
function Read-PackageMeter {
    Get-CimInstance Win32_PerfRawData_PowerMeterCounter_EnergyMeter -ErrorAction SilentlyContinue |
        Where-Object Name -eq 'RAPL_Package0_PKG' | Select-Object Energy,Timestamp_Sys100NS
}
function Invoke-MixedCase($key,$size,$mode,$round) {
    $folder = Join-Path $OutputDirectory "$key-$size-$mode-$round"
    New-Item -ItemType Directory -Force -Path $folder | Out-Null
    $log = Join-Path $folder 'callbacks.csv'
    if (Test-Path -LiteralPath $log) { throw "Existing data in $folder" }
    $exe = Join-Path $bin ("release\" + $names[$key] + '.exe')
    $process = New-Object Diagnostics.Process
    $info = $process.StartInfo
    $info.FileName = $exe
    $info.UseShellExecute = $false
    $info.WorkingDirectory = $folder
    $info.Arguments = '--demo "' + (Join-Path $root 'spikes\gui\capture.txt') + '"'
    $info.EnvironmentVariables['OPENAPE_MIXED_LOG'] = $log
    $info.EnvironmentVariables['OPENAPE_SIGNALS'] = "$size"
    $info.EnvironmentVariables['OPENAPE_MODE'] = $mode
    Write-Host "Starting $key $size $mode $round"
    [void]$process.Start()
    try {
        Start-Sleep -Seconds 2
        $first = Read-PackageMeter
        & "$PSScriptRoot\Invoke-GuiBench.ps1" -ProcessId $process.Id -OutputDirectory $folder -DurationSeconds 4 -WarmupSeconds 0
        $last = Read-PackageMeter
        if ($first -and $last) {
            @($first,$last) | Export-Csv -NoTypeInformation -Path (Join-Path $folder 'package.csv')
        }
        if (!$process.WaitForExit(15000)) { throw "No completion: $folder" }
        if ($process.ExitCode -ne 0 -or !(Test-Path -LiteralPath $log)) { throw "Invalid run: $folder" }
    } finally {
        if (!$process.HasExited) { $process.Kill() }
        $process.Dispose()
    }
}
for ($round=1; $round -le $Rounds; $round++) {
    $index = 0
    foreach ($case in '500-mixed','1000-mixed','2000-mixed','1000-daq','1000-poll') {
        $size,$mode = $case.Split('-')
        $order = if (($index + $round) % 2) { 'egui','gpui' } else { 'gpui','egui' }
        foreach ($key in $order) { Invoke-MixedCase $key $size $mode $round }
        $index++
    }
}
