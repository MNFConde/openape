$ErrorActionPreference = 'Stop'

$scriptPath = Join-Path $PSScriptRoot 'Invoke-GuiBench.ps1'
. $scriptPath

$script:Passed = 0

function Assert-True {
    param(
        [bool]$Condition,
        [string]$Message
    )

    if (-not $Condition) {
        throw "Assertion failed: $Message"
    }
    $script:Passed++
}

function Assert-Equal {
    param(
        [AllowNull()]
        [object]$Actual,
        [AllowNull()]
        [object]$Expected,
        [string]$Message
    )

    if ($Actual -ne $Expected) {
        throw "Assertion failed: $Message. Expected '$Expected', got '$Actual'."
    }
    $script:Passed++
}

function Assert-Close {
    param(
        [double]$Actual,
        [double]$Expected,
        [string]$Message,
        [double]$Tolerance = 0.000001
    )

    if ([Math]::Abs($Actual - $Expected) -gt $Tolerance) {
        throw "Assertion failed: $Message. Expected '$Expected', got '$Actual'."
    }
    $script:Passed++
}

$quoted = ConvertTo-WindowsCommandLineArgument -Value 'C:\Program Files\PresentMon.exe'
Assert-Equal $quoted '"C:\Program Files\PresentMon.exe"' 'argument with spaces is quoted'

$plain = ConvertTo-WindowsCommandLineArgument -Value '--process_id'
Assert-Equal $plain '--process_id' 'argument without spaces stays unquoted'

$trailingSlash = ConvertTo-WindowsCommandLineArgument -Value 'C:\Capture Dir\'
Assert-Equal $trailingSlash '"C:\Capture Dir\\"' 'trailing slash is escaped before closing quote'

$percent = Get-CpuPercent -CpuSeconds 1.0 -ElapsedSeconds 2.0 -LogicalProcessorCount 4
Assert-Close $percent 12.5 'target CPU percentage is normalized by logical processor count'

$percentile = Get-Percentile -SortedValues @(1.0, 2.0, 3.0, 4.0, 5.0) -Percentile 95
Assert-Close $percentile 4.8 'p95 uses linear interpolation'

$summary = Get-NumericSummary -Values @(1.0, 2.0, 3.0)
Assert-Equal $summary.status 'measured' 'numeric summary reports measured status'
Assert-Close $summary.mean 2.0 'numeric summary computes mean'
Assert-Close $summary.p50 2.0 'numeric summary computes p50'

$gpuRows = @(
    [pscustomobject]@{ Name = 'pid_42_luid_0x0_0x1_phys_0_eng_0_engtype_3D'; UtilizationPercentage = 12 },
    [pscustomobject]@{ Name = 'pid_42_luid_0x0_0x1_phys_0_eng_1_engtype_Copy'; UtilizationPercentage = 30 },
    [pscustomobject]@{ Name = 'pid_999_luid_0x0_0x1_phys_0_eng_0_engtype_3D'; UtilizationPercentage = 60 }
)
$gpu = ConvertFrom-GpuEngineRows -Rows $gpuRows -TargetPid 42
Assert-Equal $gpu.system.status 'measured' 'system GPU status is measured'
Assert-Close $gpu.system.maxEnginePercent 72 'system GPU sums processes on the same physical engine'
Assert-Close $gpu.system.rawMaxEnginePercent 72 'system GPU preserves the raw engine total'
Assert-Equal $gpu.target.status 'measured' 'target GPU status is measured'
Assert-Close $gpu.target.maxEnginePercent 30 'target GPU uses maximum matching engine utilization'
Assert-Equal $gpu.target.matchedEngineCount 2 'target GPU filters exact PID prefix'

$gpuClamped = ConvertFrom-GpuEngineRows -Rows @(
    [pscustomobject]@{ Name = 'pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D'; UtilizationPercentage = 70 },
    [pscustomobject]@{ Name = 'pid_2_luid_0x0_0x1_phys_0_eng_0_engtype_3D'; UtilizationPercentage = 55 }
) -TargetPid 1
Assert-Close $gpuClamped.system.maxEnginePercent 100 'system GPU clamps summed engine utilization to 100'
Assert-True $gpuClamped.system.cappedTo100 'system GPU records when the engine total was capped'

$gpuIdleUnknown = ConvertFrom-GpuEngineRows `
    -Rows @([pscustomobject]@{ Name = 'pid_999_luid_0x0_0x1_phys_0_eng_0_engtype_3D'; UtilizationPercentage = 80 }) `
    -TargetPid 42
Assert-Equal $gpuIdleUnknown.target.status 'unavailable' 'missing target GPU counter is unavailable, not zero'
Assert-True ($null -eq $gpuIdleUnknown.target.maxEnginePercent) 'unavailable target GPU has null percentile'

$powerCfg = ConvertFrom-PowerCfgText `
    -Text 'Power Scheme GUID: 381b4222-f694-41f0-9685-ff5bb260df2e  (Balanced)' `
    -ExitCode 0
Assert-Equal $powerCfg.status 'measured' 'powercfg text is parsed'
Assert-Equal $powerCfg.schemeGuid '381b4222-f694-41f0-9685-ff5bb260df2e' 'power scheme GUID is extracted'
Assert-Equal $powerCfg.schemeName 'Balanced' 'power scheme name is extracted'

$powerCfgInvalid = ConvertFrom-PowerCfgText -Text 'unexpected output' -ExitCode 0
Assert-Equal $powerCfgInvalid.status 'unavailable' 'missing powercfg GUID is unavailable'

$overlayGuid = ConvertTo-PowerModeGuid -Value '{961CC777-2547-4F9D-8174-7D86181B8A7A}'
Assert-Equal $overlayGuid '961cc777-2547-4f9d-8174-7d86181b8a7a' 'power mode GUID is normalized'
Assert-Equal (Get-PowerModeLabel -Guid $overlayGuid) 'Best power efficiency' 'known Windows power mode is labeled'
Assert-True ($null -eq (ConvertTo-PowerModeGuid -Value 'not-a-guid')) 'invalid power mode GUID is rejected'

$workDir = Join-Path (Join-Path $PSScriptRoot "..\..\tmp") ('.test-work-' + [Guid]::NewGuid().ToString('N'))
[void](New-Item -ItemType Directory -Path $workDir -Force)

try {
    $presentMonPath = Join-Path $workDir 'presentmon.csv'
    $presentMonLines = @(
        'Application,ProcessID,TimeInSeconds,MsBetweenPresents,Dropped',
        'app.exe,42,0,-1,0',
        'app.exe,42,1,10,0',
        'app.exe,42,2,20,1',
        'app.exe,42,3,30,0',
        'app.exe,42,4,40,false',
        'other.exe,99,4,999,0'
    )
    Write-Utf8NoBom -Path $presentMonPath -Content (($presentMonLines -join [Environment]::NewLine) + [Environment]::NewLine)

    $frames = Read-PresentMonSummary -CsvPath $presentMonPath -TargetPid 42
    Assert-Equal $frames.status 'measured' 'PresentMon summary is measured'
    Assert-Equal $frames.validFrameCount 4 'PresentMon summary ignores the negative first frame and wrong PID'
    Assert-Equal $frames.invalidFrameCount 1 'PresentMon summary records invalid first frame'
    Assert-Equal $frames.droppedFlagCount 1 'PresentMon summary counts explicit dropped flag'
    Assert-Close $frames.frameTime.min 10 'PresentMon frame time minimum'
    Assert-Close $frames.frameTime.p50 25 'PresentMon frame time p50'
    Assert-Close $frames.frameTime.p95 38.5 'PresentMon frame time p95'
    Assert-Close $frames.durationSeconds 3 'PresentMon capture span'
    Assert-Close $frames.effectiveFramesPerSecond 1 'PresentMon effective frames per second'

    $badFramesPath = Join-Path $workDir 'presentmon-bad.csv'
    Write-Utf8NoBom `
        -Path $badFramesPath `
        -Content ("Application,ProcessID,TimeInSeconds" + [Environment]::NewLine + "app.exe,42,1" + [Environment]::NewLine)
    $badFrames = Read-PresentMonSummary -CsvPath $badFramesPath -TargetPid 42
    Assert-Equal $badFrames.status 'invalid' 'PresentMon CSV without frame metric is invalid'

    $v2FramesPath = Join-Path $workDir 'presentmon-v2.csv'
    $v2FrameLines = @(
        'ProcessID,TimeInMs,FrameTime',
        '42,1000,16.0',
        '42,1016.5,17.0',
        '42,1033.5,18.0'
    )
    Write-Utf8NoBom -Path $v2FramesPath -Content (($v2FrameLines -join [Environment]::NewLine) + [Environment]::NewLine)
    $v2Frames = Read-PresentMonSummary -CsvPath $v2FramesPath -TargetPid 42
    Assert-Equal $v2Frames.status 'measured' 'PresentMon v2 FrameTime is recognized'
    Assert-Equal $v2Frames.frameTimeColumn 'FrameTime' 'PresentMon v2 frame-time column is recorded'
    Assert-Close $v2Frames.durationSeconds 0.0335 'PresentMon TimeInMs is converted to seconds'

    $powerPath = Join-Path $workDir 'power.csv'
    $powerLines = @(
        'timestamp,watts',
        '2026-12-20T00:00:00Z,100',
        '2026-12-20T00:00:01Z,110',
        '2026-12-20T00:00:02+00:00,120',
        '2026-12-20T00:00:03,130'
    )
    Write-Utf8NoBom -Path $powerPath -Content (($powerLines -join [Environment]::NewLine) + [Environment]::NewLine)

    $windowStart = [DateTimeOffset]::Parse('2026-12-20T00:00:00Z')
    $windowEnd = [DateTimeOffset]::Parse('2026-12-20T00:00:02Z')
    $power = Read-PowerCsvSummary `
        -Path $powerPath `
        -WindowStartUtc $windowStart `
        -WindowEndUtc $windowEnd `
        -TimestampColumn 'timestamp' `
        -WattsColumn 'watts'
    Assert-Equal $power.status 'measured' 'external power CSV summary is measured'
    Assert-Equal $power.inWindowSampleCount 3 'power CSV filters to capture window'
    Assert-Equal $power.invalidRowCount 1 'power CSV requires an explicit UTC offset'
    Assert-Close $power.watts.min 100 'power minimum'
    Assert-Close $power.watts.mean 110 'power mean'
    Assert-Close $power.watts.max 120 'power maximum'

    $noPower = Read-PowerCsvSummary `
        -Path '' `
        -WindowStartUtc $windowStart `
        -WindowEndUtc $windowEnd `
        -TimestampColumn 'timestamp' `
        -WattsColumn 'watts'
    Assert-Equal $noPower.status 'not_provided' 'omitted power CSV is not fabricated'
}
finally {
    if (Test-Path -LiteralPath $workDir) {
        Remove-Item -LiteralPath $workDir -Recurse -Force
    }
}

Write-Output ("PASS {0} assertions" -f $script:Passed)
