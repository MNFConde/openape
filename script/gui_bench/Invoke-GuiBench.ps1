[CmdletBinding()]
param(
    [int]$ProcessId = 0,

    [string]$OutputDirectory = '',

    [ValidateRange(1, 3600)]
    [int]$DurationSeconds = 30,

    [ValidateRange(1, 60)]
    [int]$SampleIntervalSeconds = 1,

    [ValidateRange(0, 300)]
    [int]$WarmupSeconds = 0,

    [string]$PresentMonPath = '',

    [ValidateSet('Auto', 'Long', 'Short')]
    [string]$PresentMonStyle = 'Auto',

    [string]$PowerCsvPath = '',

    [string]$PowerTimestampColumn = 'timestamp',

    [string]$PowerWattsColumn = 'watts'
)

$script:GuiBenchSchemaVersion = '1.0.0'
$script:GuiBenchToolVersion = '1.0.0'

function ConvertTo-WindowsCommandLineArgument {
    param(
        [AllowNull()]
        [string]$Value
    )

    if ($null -eq $Value -or $Value.Length -eq 0) {
        return '""'
    }

    if ($Value -notmatch '[\s"]') {
        return $Value
    }

    $escaped = [regex]::Replace($Value, '(\\*)"', '$1$1\"')
    $escaped = [regex]::Replace($escaped, '(\\+)$', '$1$1')
    return '"' + $escaped + '"'
}

function ConvertTo-DoubleOrNull {
    param(
        [AllowNull()]
        [object]$Value
    )

    if ($null -eq $Value) {
        return [pscustomobject]@{ Ok = $false; Value = $null }
    }

    $culture = [Globalization.CultureInfo]::InvariantCulture
    if (-not ($Value -is [string])) {
        try {
            $converted = [Convert]::ToDouble($Value, $culture)
            if (-not [double]::IsNaN($converted) -and -not [double]::IsInfinity($converted)) {
                return [pscustomobject]@{ Ok = $true; Value = $converted }
            }
        }
        catch {
        }
    }

    $parsed = 0.0
    $styles = [Globalization.NumberStyles]::Float
    $ok = [double]::TryParse([string]$Value, $styles, $culture, [ref]$parsed)
    if (-not $ok -or [double]::IsNaN($parsed) -or [double]::IsInfinity($parsed)) {
        return [pscustomobject]@{ Ok = $false; Value = $null }
    }

    return [pscustomobject]@{ Ok = $true; Value = $parsed }
}

function Get-Percentile {
    param(
        [double[]]$SortedValues,
        [ValidateRange(0.0, 100.0)]
        [double]$Percentile
    )

    if ($null -eq $SortedValues -or $SortedValues.Count -eq 0) {
        return $null
    }

    if ($SortedValues.Count -eq 1) {
        return [double]$SortedValues[0]
    }

    $rank = ($Percentile / 100.0) * ($SortedValues.Count - 1)
    $lower = [int][Math]::Floor($rank)
    $upper = [int][Math]::Ceiling($rank)
    if ($lower -eq $upper) {
        return [double]$SortedValues[$lower]
    }

    $fraction = $rank - $lower
    return [double]$SortedValues[$lower] +
        $fraction * ([double]$SortedValues[$upper] - [double]$SortedValues[$lower])
}

function Get-NumericSummary {
    param(
        [AllowNull()]
        [object[]]$Values
    )

    $numbers = New-Object 'System.Collections.Generic.List[double]'
    if ($null -ne $Values) {
        foreach ($value in $Values) {
            $parsed = ConvertTo-DoubleOrNull -Value $value
            if ($parsed.Ok) {
                $numbers.Add([double]$parsed.Value)
            }
        }
    }

    if ($numbers.Count -eq 0) {
        return [ordered]@{
            status = 'unavailable'
            count = 0
            min = $null
            mean = $null
            p50 = $null
            p95 = $null
            p99 = $null
            max = $null
        }
    }

    $sorted = @($numbers.ToArray() | Sort-Object)
    $sum = 0.0
    foreach ($number in $sorted) {
        $sum += [double]$number
    }

    return [ordered]@{
        status = 'measured'
        count = $sorted.Count
        min = [double]$sorted[0]
        mean = $sum / $sorted.Count
        p50 = Get-Percentile -SortedValues $sorted -Percentile 50
        p95 = Get-Percentile -SortedValues $sorted -Percentile 95
        p99 = Get-Percentile -SortedValues $sorted -Percentile 99
        max = [double]$sorted[$sorted.Count - 1]
    }
}

function Get-CpuPercent {
    param(
        [double]$CpuSeconds,
        [double]$ElapsedSeconds,
        [int]$LogicalProcessorCount
    )

    if ($ElapsedSeconds -le 0 -or $LogicalProcessorCount -le 0) {
        return $null
    }

    return ($CpuSeconds / $ElapsedSeconds / $LogicalProcessorCount) * 100.0
}

function Get-ColumnName {
    param(
        [string[]]$PropertyNames,
        [string[]]$Candidates
    )

    foreach ($candidate in $Candidates) {
        foreach ($propertyName in $PropertyNames) {
            if ($propertyName.Trim() -ieq $candidate) {
                return $propertyName
            }
        }
    }

    return $null
}

function Get-SingleLine {
    param(
        [AllowNull()]
        [object]$Value
    )

    if ($null -eq $Value) {
        return $null
    }

    return ([string]$Value -replace '\s+', ' ').Trim()
}

function Write-Utf8NoBom {
    param(
        [string]$Path,
        [string]$Content
    )

    $encoding = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Content, $encoding)
}

function Get-Sha256 {
    param(
        [string]$Path
    )

    try {
        return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    }
    catch {
        return $null
    }
}

function ConvertFrom-PowerCfgText {
    param(
        [AllowNull()]
        [string]$Text,
        [int]$ExitCode = 0
    )

    if ($ExitCode -ne 0) {
        return [ordered]@{
            status = 'unavailable'
            reason = "powercfg exited with code $ExitCode."
            schemeGuid = $null
            schemeName = $null
            raw = Get-SingleLine $Text
        }
    }

    if ([string]::IsNullOrWhiteSpace($Text)) {
        return [ordered]@{
            status = 'unavailable'
            reason = 'powercfg returned no active power scheme.'
            schemeGuid = $null
            schemeName = $null
            raw = $null
        }
    }

    $guidPattern = '[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}'
    $guidMatch = [regex]::Match($Text, $guidPattern)
    if (-not $guidMatch.Success) {
        return [ordered]@{
            status = 'unavailable'
            reason = 'powercfg output did not contain a scheme GUID.'
            schemeGuid = $null
            schemeName = $null
            raw = Get-SingleLine $Text
        }
    }

    $nameMatch = [regex]::Match($Text, '\(([^()]*)\)\s*$')
    $schemeName = $null
    if ($nameMatch.Success) {
        $schemeName = $nameMatch.Groups[1].Value.Trim()
        if ($schemeName.Length -eq 0) {
            $schemeName = $null
        }
    }

    return [ordered]@{
        status = 'measured'
        reason = $null
        schemeGuid = $guidMatch.Value.ToLowerInvariant()
        schemeName = $schemeName
        raw = Get-SingleLine $Text
    }
}

function ConvertTo-PowerModeGuid {
    param(
        [AllowNull()]
        [object]$Value
    )

    if ($null -eq $Value) {
        return $null
    }

    $text = ([string]$Value).Trim().Trim('{', '}').ToLowerInvariant()
    if ($text -notmatch '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$') {
        return $null
    }
    return $text
}

function Get-PowerModeLabel {
    param(
        [AllowNull()]
        [string]$Guid
    )

    switch ($Guid) {
        '00000000-0000-0000-0000-000000000000' { return 'Balanced' }
        '961cc777-2547-4f9d-8174-7d86181b8a7a' { return 'Best power efficiency' }
        'ded574b5-45a0-4f42-8737-46345c09c238' { return 'Best performance' }
        default { return $null }
    }
}

function Get-WindowsPowerModeOverlaySnapshot {
    $registryPath = 'HKLM:\SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes'
    try {
        $properties = Get-ItemProperty -Path $registryPath -ErrorAction Stop
        $acGuid = ConvertTo-PowerModeGuid -Value $properties.ActiveOverlayAcPowerScheme
        $dcGuid = ConvertTo-PowerModeGuid -Value $properties.ActiveOverlayDcPowerScheme
    }
    catch {
        return [ordered]@{
            status = 'unavailable'
            reason = 'Windows power mode overlay registry values were not readable: ' +
                (Get-SingleLine $_.Exception.Message)
            source = $registryPath
            acPowerModeGuid = $null
            acPowerModeLabel = $null
            dcPowerModeGuid = $null
            dcPowerModeLabel = $null
        }
    }

    if ($null -eq $acGuid -and $null -eq $dcGuid) {
        return [ordered]@{
            status = 'unavailable'
            reason = 'Windows power mode overlay registry values are absent or invalid.'
            source = $registryPath
            acPowerModeGuid = $null
            acPowerModeLabel = $null
            dcPowerModeGuid = $null
            dcPowerModeLabel = $null
        }
    }

    return [ordered]@{
        status = 'measured'
        reason = $null
        source = $registryPath
        acPowerModeGuid = $acGuid
        acPowerModeLabel = Get-PowerModeLabel -Guid $acGuid
        dcPowerModeGuid = $dcGuid
        dcPowerModeLabel = Get-PowerModeLabel -Guid $dcGuid
    }
}

function Get-PowerSourceSnapshot {
    try {
        $rows = @(Get-CimInstance `
            -Namespace 'root/wmi' `
            -ClassName 'BatteryStatus' `
            -ErrorAction Stop)
    }
    catch {
        return [ordered]@{
            status = 'unavailable'
            source = $null
            onlineInstanceCount = $null
            instanceCount = 0
            reason = 'BatteryStatus could not be queried: ' + (Get-SingleLine $_.Exception.Message)
        }
    }

    if ($rows.Count -eq 0) {
        return [ordered]@{
            status = 'unavailable'
            source = $null
            onlineInstanceCount = $null
            instanceCount = 0
            reason = 'No root/wmi BatteryStatus instances were present.'
        }
    }

    $onlineCount = 0
    $knownCount = 0
    foreach ($row in $rows) {
        if ($null -ne $row.PowerOnline) {
            $knownCount++
            if ([bool]$row.PowerOnline) {
                $onlineCount++
            }
        }
    }

    if ($knownCount -eq 0) {
        return [ordered]@{
            status = 'unavailable'
            source = $null
            onlineInstanceCount = $null
            instanceCount = $rows.Count
            reason = 'BatteryStatus rows did not contain PowerOnline values.'
        }
    }

    if ($onlineCount -eq $rows.Count) {
        $source = 'ac'
    }
    elseif ($onlineCount -eq 0) {
        $source = 'battery'
    }
    else {
        $source = 'mixed'
    }

    return [ordered]@{
        status = $(if ($knownCount -eq $rows.Count) { 'measured' } else { 'partial' })
        source = $source
        onlineInstanceCount = $onlineCount
        instanceCount = $rows.Count
        reason = $(if ($knownCount -eq $rows.Count) {
            $null
        }
        else {
            'Some BatteryStatus rows did not contain PowerOnline values.'
        })
    }
}

function Get-PowerModeSnapshot {
    $scheme = $null
    try {
        $command = Get-Command -Name 'powercfg.exe' -CommandType Application -ErrorAction Stop |
            Select-Object -First 1
    }
    catch {
        $scheme = ConvertFrom-PowerCfgText -Text $null -ExitCode 127
    }

    if ($null -eq $scheme) {
        try {
            $parts = @(& $command.Source /getactivescheme 2>&1)
            $exitCode = $LASTEXITCODE
            $text = ($parts | ForEach-Object { [string]$_ }) -join [Environment]::NewLine
            $scheme = ConvertFrom-PowerCfgText -Text $text -ExitCode $exitCode
        }
        catch {
            $reason = Get-SingleLine $_.Exception.Message
            $scheme = [ordered]@{
                status = 'unavailable'
                reason = "Could not query the active power scheme: $reason"
                schemeGuid = $null
                schemeName = $null
                raw = $null
            }
        }
    }

    $scheme['windowsPowerMode'] = Get-WindowsPowerModeOverlaySnapshot
    $scheme['powerSource'] = Get-PowerSourceSnapshot
    return $scheme
}

function Get-HardwareMetadata {
    $hardware = [ordered]@{
        operatingSystem = [ordered]@{
            status = 'unavailable'
            reason = $null
            caption = $null
            version = $null
            buildNumber = $null
            architecture = $null
        }
        computer = [ordered]@{
            status = 'unavailable'
            reason = $null
            manufacturer = $null
            model = $null
            totalPhysicalMemoryBytes = $null
        }
        cpu = [ordered]@{
            status = 'unavailable'
            reason = $null
            name = $null
            manufacturer = $null
            cores = $null
            logicalProcessors = [Environment]::ProcessorCount
            maxClockMhz = $null
        }
        gpu = [ordered]@{
            status = 'unavailable'
            reason = $null
            adapters = @()
        }
    }

    try {
        $os = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction Stop
        if ($null -eq $os) {
            throw 'Win32_OperatingSystem returned no rows.'
        }
        $hardware.operatingSystem = [ordered]@{
            status = 'measured'
            reason = $null
            caption = [string]$os.Caption
            version = [string]$os.Version
            buildNumber = [string]$os.BuildNumber
            architecture = [string]$os.OSArchitecture
        }
    }
    catch {
        $hardware.operatingSystem.reason = Get-SingleLine $_.Exception.Message
    }

    try {
        $computer = Get-CimInstance -ClassName Win32_ComputerSystem -ErrorAction Stop
        if ($null -eq $computer) {
            throw 'Win32_ComputerSystem returned no rows.'
        }
        $hardware.computer = [ordered]@{
            status = 'measured'
            reason = $null
            manufacturer = [string]$computer.Manufacturer
            model = [string]$computer.Model
            totalPhysicalMemoryBytes = [int64]$computer.TotalPhysicalMemory
        }
    }
    catch {
        $hardware.computer.reason = Get-SingleLine $_.Exception.Message
    }

    try {
        $processors = @(Get-CimInstance -ClassName Win32_Processor -ErrorAction Stop)
        if ($processors.Count -eq 0) {
            throw 'Win32_Processor returned no rows.'
        }
        $names = @($processors | ForEach-Object { [string]$_.Name } | Where-Object { $_ })
        $manufacturers = @($processors | ForEach-Object { [string]$_.Manufacturer } | Where-Object { $_ })
        $coreCount = 0
        $maxClock = 0
        foreach ($processor in $processors) {
            if ($null -ne $processor.NumberOfCores) {
                $coreCount += [int]$processor.NumberOfCores
            }
            if ($null -ne $processor.MaxClockSpeed -and [int]$processor.MaxClockSpeed -gt $maxClock) {
                $maxClock = [int]$processor.MaxClockSpeed
            }
        }

        $hardware.cpu = [ordered]@{
            status = 'measured'
            reason = $null
            name = ($names -join '; ')
            manufacturer = ($manufacturers -join '; ')
            cores = $(if ($coreCount -gt 0) { $coreCount } else { $null })
            logicalProcessors = [Environment]::ProcessorCount
            maxClockMhz = $(if ($maxClock -gt 0) { $maxClock } else { $null })
        }
    }
    catch {
        $hardware.cpu.reason = Get-SingleLine $_.Exception.Message
    }

    try {
        $rows = @(Get-CimInstance -ClassName Win32_VideoController -ErrorAction Stop)
        if ($rows.Count -eq 0) {
            throw 'Win32_VideoController returned no rows.'
        }

        $adapters = @()
        foreach ($row in $rows) {
            $adapterRam = $null
            if ($null -ne $row.AdapterRAM) {
                $adapterRam = [int64]$row.AdapterRAM
            }
            $adapters += [ordered]@{
                name = [string]$row.Name
                driverVersion = [string]$row.DriverVersion
                adapterRamBytes = $adapterRam
                pnpDeviceId = [string]$row.PNPDeviceID
                status = [string]$row.Status
            }
        }

        $hardware.gpu = [ordered]@{
            status = 'measured'
            reason = $null
            adapters = $adapters
        }
    }
    catch {
        $hardware.gpu.reason = Get-SingleLine $_.Exception.Message
    }

    return $hardware
}

function Get-ProcessIdentity {
    param(
        [System.Diagnostics.Process]$Process
    )

    $startTimeUtc = $null
    $startReason = $null
    try {
        $startTimeUtc = $Process.StartTime.ToUniversalTime().ToString('o')
    }
    catch {
        $startReason = Get-SingleLine $_.Exception.Message
    }

    $executablePath = $null
    $pathReason = $null
    try {
        $executablePath = $Process.MainModule.FileName
    }
    catch {
        $pathReason = Get-SingleLine $_.Exception.Message
    }

    return [ordered]@{
        pid = $Process.Id
        processName = $Process.ProcessName
        executablePath = $executablePath
        executablePathStatus = $(if ($null -ne $executablePath) { 'measured' } else { 'unavailable' })
        executablePathReason = $pathReason
        startTimeUtc = $startTimeUtc
        startTimeStatus = $(if ($null -ne $startTimeUtc) { 'measured' } else { 'unavailable' })
        startTimeReason = $startReason
    }
}

function Get-TargetSnapshot {
    param(
        [System.Diagnostics.Process]$Process,
        [AllowNull()]
        [object]$ExpectedStartTimeUtc
    )

    $Process.Refresh()
    if ($Process.HasExited) {
        throw "Target process $($Process.Id) exited during capture."
    }

    if ($null -ne $ExpectedStartTimeUtc) {
        $actualStart = $Process.StartTime.ToUniversalTime()
        $expectedStart = [DateTime]$ExpectedStartTimeUtc
        $differenceMs = [Math]::Abs(($actualStart - $expectedStart).TotalMilliseconds)
        if ($differenceMs -gt 100) {
            throw "PID $($Process.Id) was reused by another process during capture."
        }
    }

    return [ordered]@{
        stopwatchTicks = [System.Diagnostics.Stopwatch]::GetTimestamp()
        cpuTicks = [int64]$Process.TotalProcessorTime.Ticks
        workingSetBytes = [int64]$Process.WorkingSet64
        privateBytes = [int64]$Process.PrivateMemorySize64
    }
}

function Get-SystemCpuSnapshot {
    try {
        $row = Get-CimInstance `
            -ClassName Win32_PerfFormattedData_PerfOS_Processor `
            -Filter "Name='_Total'" `
            -ErrorAction Stop |
            Select-Object -First 1
        if ($null -eq $row) {
            return [ordered]@{
                status = 'unavailable'
                percent = $null
                reason = 'PerfOS_Processor(_Total) returned no rows.'
            }
        }

        $parsed = ConvertTo-DoubleOrNull -Value $row.PercentProcessorTime
        if (-not $parsed.Ok) {
            return [ordered]@{
                status = 'unavailable'
                percent = $null
                reason = 'PerfOS_Processor(_Total) did not return a finite percentage.'
            }
        }

        return [ordered]@{
            status = 'measured'
            percent = [double]$parsed.Value
            reason = $null
        }
    }
    catch {
        return [ordered]@{
            status = 'unavailable'
            percent = $null
            reason = Get-SingleLine $_.Exception.Message
        }
    }
}

function ConvertFrom-GpuEngineRows {
    param(
        [AllowNull()]
        [object[]]$Rows,
        [int]$TargetPid
    )

    $engineTotals = @{}
    $targetValues = New-Object 'System.Collections.Generic.List[double]'
    $systemNumericCount = 0
    $targetMatchCount = 0
    $targetNumericCount = 0
    $targetPattern = '^pid_' + [regex]::Escape([string]$TargetPid) + '_'

    if ($null -ne $Rows) {
        foreach ($row in $Rows) {
            $nameText = $null
            if ($null -ne $row) {
                $nameText = [string]$row.Name
            }

            $parsed = $null
            if ($null -ne $row) {
                $parsed = ConvertTo-DoubleOrNull -Value $row.UtilizationPercentage
            }
            if ($null -ne $parsed -and $parsed.Ok -and [double]$parsed.Value -ge 0.0) {
                $engineKey = $nameText
                if ($null -ne $engineKey) {
                    $engineKey = [regex]::Replace($engineKey, '^pid_[0-9]+_', '')
                }
                if ([string]::IsNullOrWhiteSpace($engineKey)) {
                    $engineKey = '__unnamed_engine_' + $systemNumericCount
                }
                if (-not $engineTotals.ContainsKey($engineKey)) {
                    $engineTotals[$engineKey] = 0.0
                }
                $engineTotals[$engineKey] = [double]$engineTotals[$engineKey] +
                    [double]$parsed.Value
                $systemNumericCount++
            }

            if ($null -ne $nameText -and $nameText -match $targetPattern) {
                $targetMatchCount++
                if ($null -ne $parsed -and $parsed.Ok -and [double]$parsed.Value -ge 0.0) {
                    $targetValues.Add([double]$parsed.Value)
                    $targetNumericCount++
                }
            }
        }
    }

    if ($systemNumericCount -gt 0) {
        $rawMax = 0.0
        foreach ($total in $engineTotals.Values) {
            if ([double]$total -gt $rawMax) {
                $rawMax = [double]$total
            }
        }
        $boundedMax = [Math]::Min(100.0, [Math]::Max(0.0, $rawMax))
        $system = [ordered]@{
            status = 'measured'
            maxEnginePercent = $boundedMax
            rawMaxEnginePercent = $rawMax
            cappedTo100 = $rawMax -gt 100.0
            engineSampleCount = $systemNumericCount
            reason = $null
        }
    }
    else {
        $system = [ordered]@{
            status = 'unavailable'
            maxEnginePercent = $null
            rawMaxEnginePercent = $null
            cappedTo100 = $null
            engineSampleCount = 0
            reason = $(if ($null -eq $Rows -or $Rows.Count -eq 0) {
                'GPU Engine performance counters returned no instances.'
            }
            else {
                'GPU Engine performance counters returned no finite utilization values.'
            })
        }
    }

    if ($targetNumericCount -gt 0) {
        $target = [ordered]@{
            status = 'measured'
            maxEnginePercent = ($targetValues.ToArray() | Measure-Object -Maximum).Maximum
            matchedEngineCount = $targetMatchCount
            engineSampleCount = $targetNumericCount
            reason = $null
        }
    }
    elseif ($targetMatchCount -gt 0) {
        $target = [ordered]@{
            status = 'unavailable'
            maxEnginePercent = $null
            matchedEngineCount = $targetMatchCount
            engineSampleCount = 0
            reason = 'GPU Engine instances matched the target PID but had no numeric utilization.'
        }
    }
    else {
        $target = [ordered]@{
            status = 'unavailable'
            maxEnginePercent = $null
            matchedEngineCount = 0
            engineSampleCount = 0
            reason = 'No GPU Engine instance matched pid_' + $TargetPid + '_ during this sample.'
        }
    }

    return [ordered]@{
        system = $system
        target = $target
    }
}

function Get-GpuSnapshot {
    param(
        [int]$TargetPid
    )

    try {
        $rows = @(Get-CimInstance `
            -ClassName Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine `
            -ErrorAction Stop)
        return ConvertFrom-GpuEngineRows -Rows $rows -TargetPid $TargetPid
    }
    catch {
        $reason = Get-SingleLine $_.Exception.Message
        return [ordered]@{
            system = [ordered]@{
                status = 'unavailable'
                maxEnginePercent = $null
                rawMaxEnginePercent = $null
                cappedTo100 = $null
                engineSampleCount = 0
                reason = $reason
            }
            target = [ordered]@{
                status = 'unavailable'
                maxEnginePercent = $null
                matchedEngineCount = 0
                engineSampleCount = 0
                reason = $reason
            }
        }
    }
}

function Find-PresentMonExecutable {
    param(
        [string]$ConfiguredPath
    )

    $requested = -not [string]::IsNullOrWhiteSpace($ConfiguredPath)
    if ($requested) {
        if (Test-Path -LiteralPath $ConfiguredPath -PathType Leaf) {
            try {
                $resolved = (Resolve-Path -LiteralPath $ConfiguredPath).Path
                return [ordered]@{
                    status = 'available'
                    requested = $true
                    executablePath = $resolved
                    reason = $null
                }
            }
            catch {
                return [ordered]@{
                    status = 'unavailable'
                    requested = $true
                    executablePath = $null
                    reason = 'Configured PresentMon path could not be resolved: ' + (Get-SingleLine $_.Exception.Message)
                }
            }
        }

        try {
            $command = Get-Command -Name $ConfiguredPath -CommandType Application -ErrorAction Stop |
                Select-Object -First 1
            return [ordered]@{
                status = 'available'
                requested = $true
                executablePath = $command.Source
                reason = $null
            }
        }
        catch {
            return [ordered]@{
                status = 'unavailable'
                requested = $true
                executablePath = $null
                reason = 'Configured PresentMon executable was not found: ' + $ConfiguredPath
            }
        }
    }

    try {
        $matches = @(Get-Command -Name 'PresentMon*.exe' -CommandType Application -ErrorAction SilentlyContinue)
    }
    catch {
        $matches = @()
    }

    if ($matches.Count -eq 0) {
        return [ordered]@{
            status = 'unavailable'
            requested = $false
            executablePath = $null
            reason = 'PresentMon was not found on PATH; no download was attempted.'
        }
    }

    $exact = @($matches | Where-Object {
        [System.IO.Path]::GetFileName($_.Source) -ieq 'PresentMon.exe'
    })
    if ($exact.Count -gt 0) {
        $chosen = $exact[0]
    }
    else {
        $chosen = @($matches | Sort-Object Source -Descending)[0]
    }

    return [ordered]@{
        status = 'available'
        requested = $false
        executablePath = $chosen.Source
        reason = $null
    }
}

function Resolve-PresentMonStyle {
    param(
        [string]$ExecutablePath,
        [ValidateSet('Auto', 'Long', 'Short')]
        [string]$RequestedStyle
    )

    if ($RequestedStyle -eq 'Long' -or $RequestedStyle -eq 'Short') {
        return [ordered]@{
            style = $RequestedStyle
            source = 'parameter'
            reason = $null
        }
    }

    try {
        $helpLines = @(& $ExecutablePath '--help' 2>&1)
        $helpText = ($helpLines | ForEach-Object { [string]$_ }) -join [Environment]::NewLine
    }
    catch {
        return [ordered]@{
            style = 'Long'
            source = 'fallback'
            reason = 'PresentMon help probe failed; using current double-dash arguments.'
        }
    }

    if ($helpText -match '(?<!\S)--process_id(?=\s|$)') {
        return [ordered]@{
            style = 'Long'
            source = 'help'
            reason = $null
        }
    }

    if ($helpText -match '(?<!\S)-process_id(?=\s|$)') {
        return [ordered]@{
            style = 'Short'
            source = 'help'
            reason = $null
        }
    }

    return [ordered]@{
        style = 'Long'
        source = 'fallback'
        reason = 'PresentMon help output did not identify an argument style; using current double-dash arguments.'
    }
}

function Get-PresentMonArguments {
    param(
        [ValidateSet('Long', 'Short')]
        [string]$Style,
        [int]$TargetPid,
        [string]$OutputCsvPath,
        [int]$Duration
    )

    $prefix = '--'
    if ($Style -eq 'Short') {
        $prefix = '-'
    }

    return @(
        ($prefix + 'process_id'),
        [string]$TargetPid,
        ($prefix + 'output_file'),
        $OutputCsvPath,
        ($prefix + 'timed'),
        [string]$Duration,
        ($prefix + 'terminate_after_timed')
    )
}

function Start-PresentMonCapture {
    param(
        [int]$TargetPid,
        [string]$ExecutablePath,
        [ValidateSet('Long', 'Short')]
        [string]$Style,
        [int]$Duration,
        [string]$OutputCsvPath,
        [string]$StdoutPath,
        [string]$StderrPath
    )

    $arguments = Get-PresentMonArguments `
        -Style $Style `
        -TargetPid $TargetPid `
        -OutputCsvPath $OutputCsvPath `
        -Duration $Duration
    $escapedArguments = @($arguments | ForEach-Object {
        ConvertTo-WindowsCommandLineArgument -Value ([string]$_)
    })
    $argumentText = $escapedArguments -join ' '

    try {
        $process = Start-Process `
            -FilePath $ExecutablePath `
            -ArgumentList $argumentText `
            -RedirectStandardOutput $StdoutPath `
            -RedirectStandardError $StderrPath `
            -NoNewWindow `
            -PassThru `
            -ErrorAction Stop
        return [ordered]@{
            status = 'running'
            process = $process
            reason = $null
            arguments = $arguments
        }
    }
    catch {
        return [ordered]@{
            status = 'unavailable'
            process = $null
            reason = 'PresentMon could not be started: ' + (Get-SingleLine $_.Exception.Message)
            arguments = $arguments
        }
    }
}

function Complete-PresentMonProcess {
    param(
        [AllowNull()]
        [System.Diagnostics.Process]$Process,
        [int]$GraceSeconds = 10
    )

    if ($null -eq $Process) {
        return [ordered]@{
            exitCode = $null
            timedOut = $false
            terminatedByScript = $false
            reason = $null
        }
    }

    $timedOut = $false
    $terminatedByScript = $false
    try {
        if (-not $Process.WaitForExit($GraceSeconds * 1000)) {
            $timedOut = $true
            $terminatedByScript = $true
            try {
                $Process.Kill()
                [void]$Process.WaitForExit(3000)
            }
            catch {
            }
        }

        $exitCode = $null
        if ($Process.HasExited) {
            $exitCode = $Process.ExitCode
        }

        return [ordered]@{
            exitCode = $exitCode
            timedOut = $timedOut
            terminatedByScript = $terminatedByScript
            reason = $(if ($timedOut) { "PresentMon did not exit within $GraceSeconds seconds after the timed capture." } else { $null })
        }
    }
    catch {
        return [ordered]@{
            exitCode = $null
            timedOut = $false
            terminatedByScript = $false
            reason = 'Could not collect PresentMon process status: ' + (Get-SingleLine $_.Exception.Message)
        }
    }
}

function Read-PresentMonSummary {
    param(
        [string]$CsvPath,
        [int]$TargetPid
    )

    if (-not (Test-Path -LiteralPath $CsvPath -PathType Leaf)) {
        return [ordered]@{
            status = 'unavailable'
            reason = 'PresentMon did not create a CSV file.'
            validFrameCount = 0
            invalidFrameCount = 0
            targetRowCount = 0
            droppedFlagCount = $null
            durationSeconds = $null
            effectiveFramesPerSecond = $null
            frameTime = $null
            frameTimeColumn = $null
            interpretation = 'Frame time is not available.'
        }
    }

    try {
        $rows = @(Import-Csv -LiteralPath $CsvPath -ErrorAction Stop)
    }
    catch {
        return [ordered]@{
            status = 'invalid'
            reason = 'PresentMon CSV could not be parsed: ' + (Get-SingleLine $_.Exception.Message)
            validFrameCount = 0
            invalidFrameCount = 0
            targetRowCount = 0
            droppedFlagCount = $null
            durationSeconds = $null
            effectiveFramesPerSecond = $null
            frameTime = $null
            frameTimeColumn = $null
            interpretation = 'Frame time is not available.'
        }
    }

    if ($rows.Count -eq 0) {
        return [ordered]@{
            status = 'unavailable'
            reason = 'PresentMon CSV contained no data rows.'
            validFrameCount = 0
            invalidFrameCount = 0
            targetRowCount = 0
            droppedFlagCount = $null
            durationSeconds = $null
            effectiveFramesPerSecond = $null
            frameTime = $null
            frameTimeColumn = $null
            interpretation = 'Frame time is not available.'
        }
    }

    $propertyNames = @($rows[0].PSObject.Properties | ForEach-Object { $_.Name })
    $frameColumn = Get-ColumnName `
        -PropertyNames $propertyNames `
        -Candidates @('MsBetweenPresents', 'FrameTime', 'Frame Time')
    $processIdColumn = Get-ColumnName `
        -PropertyNames $propertyNames `
        -Candidates @('ProcessID', 'ProcessId', 'pid')
    $timeColumn = Get-ColumnName `
        -PropertyNames $propertyNames `
        -Candidates @('TimeInSeconds', 'TimeInMs')
    $droppedColumn = Get-ColumnName `
        -PropertyNames $propertyNames `
        -Candidates @('Dropped')

    if ($null -eq $frameColumn) {
        return [ordered]@{
            status = 'invalid'
            reason = 'PresentMon CSV does not contain a recognized frame-time column.'
            validFrameCount = 0
            invalidFrameCount = $rows.Count
            targetRowCount = 0
            droppedFlagCount = $null
            durationSeconds = $null
            effectiveFramesPerSecond = $null
            frameTime = $null
            frameTimeColumn = $null
            interpretation = 'Frame time is not available.'
        }
    }

    $validFrameTimes = New-Object 'System.Collections.Generic.List[double]'
    $validTimes = New-Object 'System.Collections.Generic.List[double]'
    $timeScale = 1.0
    if ($null -ne $timeColumn -and $timeColumn.Trim() -ieq 'TimeInMs') {
        $timeScale = 0.001
    }
    $targetRowCount = 0
    $invalidFrameCount = 0
    $droppedFlagCount = 0

    foreach ($row in $rows) {
        if ($null -ne $processIdColumn) {
            $rowPid = 0
            $pidOk = [int]::TryParse([string]$row.$processIdColumn, [ref]$rowPid)
            if (-not $pidOk) {
                $invalidFrameCount++
                continue
            }
            if ($rowPid -ne $TargetPid) {
                continue
            }
        }

        $targetRowCount++
        $frameValue = ConvertTo-DoubleOrNull -Value $row.$frameColumn
        if (-not $frameValue.Ok -or [double]$frameValue.Value -lt 0) {
            $invalidFrameCount++
            continue
        }

        $validFrameTimes.Add([double]$frameValue.Value)

        if ($null -ne $timeColumn) {
            $timeValue = ConvertTo-DoubleOrNull -Value $row.$timeColumn
            if ($timeValue.Ok) {
                $validTimes.Add([double]$timeValue.Value * $timeScale)
            }
        }

        if ($null -ne $droppedColumn) {
            $dropText = ([string]$row.$droppedColumn).Trim()
            $dropNumber = 0
            $dropOk = [int]::TryParse($dropText, [ref]$dropNumber)
            if (($dropOk -and $dropNumber -ne 0) -or $dropText -ieq 'true') {
                $droppedFlagCount++
            }
        }
    }

    if ($targetRowCount -eq 0) {
        return [ordered]@{
            status = 'unavailable'
            reason = "PresentMon CSV contained no rows for target PID $TargetPid."
            validFrameCount = 0
            invalidFrameCount = $invalidFrameCount
            targetRowCount = 0
            droppedFlagCount = $(if ($null -eq $droppedColumn) { $null } else { $droppedFlagCount })
            durationSeconds = $null
            effectiveFramesPerSecond = $null
            frameTime = $null
            frameTimeColumn = $frameColumn
            interpretation = 'Frame time is not available.'
        }
    }

    if ($validFrameTimes.Count -eq 0) {
        return [ordered]@{
            status = 'unavailable'
            reason = 'PresentMon rows existed for the target PID, but none had a valid frame time.'
            validFrameCount = 0
            invalidFrameCount = $invalidFrameCount
            targetRowCount = $targetRowCount
            droppedFlagCount = $(if ($null -eq $droppedColumn) { $null } else { $droppedFlagCount })
            durationSeconds = $null
            effectiveFramesPerSecond = $null
            frameTime = $null
            frameTimeColumn = $frameColumn
            interpretation = 'Frame time is not available.'
        }
    }

    $durationSeconds = $null
    $effectiveFps = $null
    if ($validTimes.Count -ge 2) {
        $timeStats = @($validTimes.ToArray() | Measure-Object -Minimum -Maximum)
        $durationSeconds = [double]$timeStats[0].Maximum - [double]$timeStats[0].Minimum
        if ($durationSeconds -gt 0 -and $validFrameTimes.Count -gt 1) {
            $effectiveFps = ($validFrameTimes.Count - 1) / $durationSeconds
        }
    }

    $frameSummary = Get-NumericSummary -Values $validFrameTimes.ToArray()
    if ($frameColumn -ieq 'MsBetweenPresents') {
        $interpretation = 'PresentMon MsBetweenPresents is the interval between consecutive Present calls in milliseconds; it is not GPU render execution time.'
    }
    else {
        $interpretation = 'PresentMon FrameTime is a frame-duration metric in milliseconds; it is not GPU render execution time.'
    }
    return [ordered]@{
        status = 'measured'
        reason = $null
        validFrameCount = $validFrameTimes.Count
        invalidFrameCount = $invalidFrameCount
        targetRowCount = $targetRowCount
        droppedFlagCount = $(if ($null -eq $droppedColumn) { $null } else { $droppedFlagCount })
        durationSeconds = $durationSeconds
        effectiveFramesPerSecond = $effectiveFps
        frameTime = $frameSummary
        frameTimeColumn = $frameColumn
        interpretation = $interpretation
    }
}

function Read-PowerCsvSummary {
    param(
        [string]$Path,
        [DateTimeOffset]$WindowStartUtc,
        [DateTimeOffset]$WindowEndUtc,
        [string]$TimestampColumn,
        [string]$WattsColumn
    )

    if ([string]::IsNullOrWhiteSpace($Path)) {
        return [ordered]@{
            status = 'not_provided'
            reason = 'No external whole-machine power CSV was provided.'
            sourcePath = $null
            sourceSha256 = $null
            timestampColumn = $TimestampColumn
            wattsColumn = $WattsColumn
            timestampFormat = 'ISO 8601 with Z or explicit UTC offset'
            windowStartUtc = $WindowStartUtc.ToUniversalTime().ToString('o')
            windowEndUtc = $WindowEndUtc.ToUniversalTime().ToString('o')
            inWindowSampleCount = 0
            invalidRowCount = 0
            watts = $null
            caveat = 'Whole-machine power must come from an external meter. It is never inferred from software telemetry.'
        }
    }

    try {
        $fullPath = [System.IO.Path]::GetFullPath($Path)
    }
    catch {
        $fullPath = $Path
    }

    if (-not (Test-Path -LiteralPath $fullPath -PathType Leaf)) {
        return [ordered]@{
            status = 'unavailable'
            reason = 'External power CSV was not found: ' + $fullPath
            sourcePath = $fullPath
            sourceSha256 = $null
            timestampColumn = $TimestampColumn
            wattsColumn = $WattsColumn
            timestampFormat = 'ISO 8601 with Z or explicit UTC offset'
            windowStartUtc = $WindowStartUtc.ToUniversalTime().ToString('o')
            windowEndUtc = $WindowEndUtc.ToUniversalTime().ToString('o')
            inWindowSampleCount = 0
            invalidRowCount = 0
            watts = $null
            caveat = 'Whole-machine power must come from an external meter. It is never inferred from software telemetry.'
        }
    }

    try {
        $rows = @(Import-Csv -LiteralPath $fullPath -ErrorAction Stop)
    }
    catch {
        return [ordered]@{
            status = 'invalid'
            reason = 'External power CSV could not be parsed: ' + (Get-SingleLine $_.Exception.Message)
            sourcePath = $fullPath
            sourceSha256 = Get-Sha256 -Path $fullPath
            timestampColumn = $TimestampColumn
            wattsColumn = $WattsColumn
            timestampFormat = 'ISO 8601 with Z or explicit UTC offset'
            windowStartUtc = $WindowStartUtc.ToUniversalTime().ToString('o')
            windowEndUtc = $WindowEndUtc.ToUniversalTime().ToString('o')
            inWindowSampleCount = 0
            invalidRowCount = 0
            watts = $null
            caveat = 'Whole-machine power must come from an external meter. It is never inferred from software telemetry.'
        }
    }

    if ($rows.Count -eq 0) {
        return [ordered]@{
            status = 'invalid'
            reason = 'External power CSV contained no data rows.'
            sourcePath = $fullPath
            sourceSha256 = Get-Sha256 -Path $fullPath
            timestampColumn = $TimestampColumn
            wattsColumn = $WattsColumn
            timestampFormat = 'ISO 8601 with Z or explicit UTC offset'
            windowStartUtc = $WindowStartUtc.ToUniversalTime().ToString('o')
            windowEndUtc = $WindowEndUtc.ToUniversalTime().ToString('o')
            inWindowSampleCount = 0
            invalidRowCount = 0
            watts = $null
            caveat = 'Whole-machine power must come from an external meter. It is never inferred from software telemetry.'
        }
    }

    $propertyNames = @($rows[0].PSObject.Properties | ForEach-Object { $_.Name })
    $actualTimestampColumn = Get-ColumnName `
        -PropertyNames $propertyNames `
        -Candidates @($TimestampColumn)
    $actualWattsColumn = Get-ColumnName `
        -PropertyNames $propertyNames `
        -Candidates @($WattsColumn)

    if ($null -eq $actualTimestampColumn -or $null -eq $actualWattsColumn) {
        $missing = @()
        if ($null -eq $actualTimestampColumn) {
            $missing += $TimestampColumn
        }
        if ($null -eq $actualWattsColumn) {
            $missing += $WattsColumn
        }
        return [ordered]@{
            status = 'invalid'
            reason = 'External power CSV is missing required column(s): ' + ($missing -join ', ') + '.'
            sourcePath = $fullPath
            sourceSha256 = Get-Sha256 -Path $fullPath
            timestampColumn = $TimestampColumn
            wattsColumn = $WattsColumn
            timestampFormat = 'ISO 8601 with Z or explicit UTC offset'
            windowStartUtc = $WindowStartUtc.ToUniversalTime().ToString('o')
            windowEndUtc = $WindowEndUtc.ToUniversalTime().ToString('o')
            inWindowSampleCount = 0
            invalidRowCount = 0
            watts = $null
            caveat = 'Whole-machine power must come from an external meter. It is never inferred from software telemetry.'
        }
    }

    $inWindowValues = New-Object 'System.Collections.Generic.List[double]'
    $invalidRowCount = 0
    $culture = [Globalization.CultureInfo]::InvariantCulture
    $offsetPattern = '(?i)(Z|[+-][0-9]{2}:[0-9]{2})\s*$'

    foreach ($row in $rows) {
        $timestampText = ([string]$row.$actualTimestampColumn).Trim()
        if ($timestampText -notmatch $offsetPattern) {
            $invalidRowCount++
            continue
        }

        $timestamp = [DateTimeOffset]::MinValue
        try {
            $timestamp = [DateTimeOffset]::Parse($timestampText, $culture, [Globalization.DateTimeStyles]::None)
        }
        catch {
            $invalidRowCount++
            continue
        }

        $wattsValue = ConvertTo-DoubleOrNull -Value $row.$actualWattsColumn
        if (-not $wattsValue.Ok -or [double]$wattsValue.Value -lt 0) {
            $invalidRowCount++
            continue
        }

        if ($timestamp -ge $WindowStartUtc -and $timestamp -le $WindowEndUtc) {
            $inWindowValues.Add([double]$wattsValue.Value)
        }
    }

    if ($inWindowValues.Count -eq 0) {
        return [ordered]@{
            status = 'unavailable'
            reason = 'External power CSV had no valid samples inside the capture window.'
            sourcePath = $fullPath
            sourceSha256 = Get-Sha256 -Path $fullPath
            timestampColumn = $actualTimestampColumn
            wattsColumn = $actualWattsColumn
            timestampFormat = 'ISO 8601 with Z or explicit UTC offset'
            windowStartUtc = $WindowStartUtc.ToUniversalTime().ToString('o')
            windowEndUtc = $WindowEndUtc.ToUniversalTime().ToString('o')
            inWindowSampleCount = 0
            invalidRowCount = $invalidRowCount
            watts = $null
            caveat = 'Whole-machine power must come from an external meter. It is never inferred from software telemetry.'
        }
    }

    return [ordered]@{
        status = 'measured'
        reason = $null
        sourcePath = $fullPath
        sourceSha256 = Get-Sha256 -Path $fullPath
        timestampColumn = $actualTimestampColumn
        wattsColumn = $actualWattsColumn
        timestampFormat = 'ISO 8601 with Z or explicit UTC offset'
        windowStartUtc = $WindowStartUtc.ToUniversalTime().ToString('o')
        windowEndUtc = $WindowEndUtc.ToUniversalTime().ToString('o')
        inWindowSampleCount = $inWindowValues.Count
        invalidRowCount = $invalidRowCount
        watts = Get-NumericSummary -Values $inWindowValues.ToArray()
        caveat = 'Whole-machine power must come from an external meter. It is never inferred from software telemetry.'
    }
}

function Invoke-GuiBenchCollection {
    param(
        [int]$TargetProcessId,
        [string]$RequestedOutputDirectory,
        [int]$CaptureDurationSeconds,
        [int]$IntervalSeconds,
        [int]$Warmup,
        [string]$RequestedPresentMonPath,
        [ValidateSet('Auto', 'Long', 'Short')]
        [string]$RequestedPresentMonStyle,
        [string]$RequestedPowerCsvPath,
        [string]$RequestedPowerTimestampColumn,
        [string]$RequestedPowerWattsColumn
    )

    if ($TargetProcessId -le 0) {
        throw 'ProcessId must be greater than zero.'
    }

    $targetProcess = Get-Process -Id $TargetProcessId -ErrorAction Stop
    $targetIdentity = Get-ProcessIdentity -Process $targetProcess
    $expectedStartTime = $null
    try {
        $expectedStartTime = $targetProcess.StartTime.ToUniversalTime()
    }
    catch {
        $expectedStartTime = $null
    }

    if ([string]::IsNullOrWhiteSpace($RequestedOutputDirectory)) {
        $stamp = [DateTimeOffset]::UtcNow.ToString('yyyyMMddTHHmmssZ')
        $directoryName = "guibench-$TargetProcessId-$stamp"
        $outputDirectory = [System.IO.Path]::GetFullPath((Join-Path (Get-Location).Path $directoryName))
    }
    else {
        $outputDirectory = [System.IO.Path]::GetFullPath($RequestedOutputDirectory)
    }

    if (Test-Path -LiteralPath $outputDirectory) {
        $existing = @(Get-ChildItem -LiteralPath $outputDirectory -Force -ErrorAction Stop)
        if ($existing.Count -gt 0) {
            throw "Output directory is not empty: $outputDirectory"
        }
    }
    else {
        [void](New-Item -ItemType Directory -Path $outputDirectory -Force)
    }

    $collectorStartedUtc = [DateTimeOffset]::UtcNow
    $hardware = Get-HardwareMetadata

    if ($Warmup -gt 0) {
        [System.Threading.Thread]::Sleep($Warmup * 1000)
        $null = Get-TargetSnapshot -Process $targetProcess -ExpectedStartTimeUtc $expectedStartTime
    }

    $presentMonCsvPath = Join-Path $outputDirectory 'presentmon.csv'
    $presentMonStdoutPath = Join-Path $outputDirectory 'presentmon.stdout.txt'
    $presentMonStderrPath = Join-Path $outputDirectory 'presentmon.stderr.txt'
    $presentMonDiscovery = Find-PresentMonExecutable -ConfiguredPath $RequestedPresentMonPath
    $presentMonRun = [ordered]@{
        status = 'not_started'
        process = $null
        reason = $null
        arguments = @()
    }
    $presentMonStyleInfo = [ordered]@{
        style = $null
        source = 'not_applicable'
        reason = $null
    }

    if ($presentMonDiscovery.status -eq 'available') {
        $presentMonStyleInfo = Resolve-PresentMonStyle `
            -ExecutablePath $presentMonDiscovery.executablePath `
            -RequestedStyle $RequestedPresentMonStyle
    }

    $powerAtCaptureStart = Get-PowerModeSnapshot
    $null = Get-SystemCpuSnapshot
    $null = Get-GpuSnapshot -TargetPid $TargetProcessId

    if ($presentMonDiscovery.status -eq 'available') {
        $presentMonRun = Start-PresentMonCapture `
            -TargetPid $TargetProcessId `
            -ExecutablePath $presentMonDiscovery.executablePath `
            -Style $presentMonStyleInfo.style `
            -Duration $CaptureDurationSeconds `
            -OutputCsvPath $presentMonCsvPath `
            -StdoutPath $presentMonStdoutPath `
            -StderrPath $presentMonStderrPath
    }
    else {
        $presentMonRun.reason = $presentMonDiscovery.reason
    }

    $captureStartedAt = [DateTimeOffset]::UtcNow
    $captureClock = [System.Diagnostics.Stopwatch]::StartNew()
    $samples = New-Object 'System.Collections.Generic.List[object]'
    $captureStatus = 'complete'
    $captureStopReason = $null
    $logicalProcessorCount = [Environment]::ProcessorCount
    $previousSnapshot = $null
    $lastTargetSnapshotAt = $captureStartedAt
    $collectionFinishedAt = $captureStartedAt

    try {
        $previousSnapshot = Get-TargetSnapshot `
            -Process $targetProcess `
            -ExpectedStartTimeUtc $expectedStartTime
    }
    catch {
        $captureStatus = 'aborted'
        $captureStopReason = Get-SingleLine $_.Exception.Message
    }

    if ($captureStatus -eq 'complete') {
        $durationMs = [int64]$CaptureDurationSeconds * 1000
        $intervalMs = [int64]$IntervalSeconds * 1000
        $nextBoundaryMs = [Math]::Min($intervalMs, $durationMs)
        $sampleIndex = 0

        while ($true) {
            $elapsedMs = $captureClock.ElapsedMilliseconds
            $remainingMs = $durationMs - $elapsedMs
            if ($remainingMs -le 0) {
                break
            }

            $sleepMs = $nextBoundaryMs - $elapsedMs
            if ($sleepMs -gt 0) {
                [System.Threading.Thread]::Sleep([int][Math]::Min($sleepMs, [int64][int]::MaxValue))
            }

            try {
                $currentSnapshot = Get-TargetSnapshot `
                    -Process $targetProcess `
                    -ExpectedStartTimeUtc $expectedStartTime
            }
            catch {
                $captureStatus = 'aborted'
                $captureStopReason = Get-SingleLine $_.Exception.Message
                break
            }

            $targetSnapshotAt = [DateTimeOffset]::UtcNow
            $lastTargetSnapshotAt = $targetSnapshotAt
            $sampleIndex++
            $monotonicElapsedTicks = [int64]$currentSnapshot.stopwatchTicks -
                [int64]$previousSnapshot.stopwatchTicks
            $elapsedSeconds = $monotonicElapsedTicks /
                [double][System.Diagnostics.Stopwatch]::Frequency
            $cpuTicks = [int64]$currentSnapshot.cpuTicks -
                [int64]$previousSnapshot.cpuTicks
            $cpuSeconds = $cpuTicks / [double][TimeSpan]::TicksPerSecond
            $targetCpuPercent = Get-CpuPercent `
                -CpuSeconds $cpuSeconds `
                -ElapsedSeconds $elapsedSeconds `
                -LogicalProcessorCount $logicalProcessorCount
            $systemCpu = Get-SystemCpuSnapshot
            $gpu = Get-GpuSnapshot -TargetPid $TargetProcessId

            $samples.Add([ordered]@{
                sampleIndex = $sampleIndex
                timestampUtc = $targetSnapshotAt.ToString('o')
                collectedAtUtc = [DateTimeOffset]::UtcNow.ToString('o')
                intervalSeconds = $elapsedSeconds
                targetCpuCoreSeconds = $cpuSeconds
                targetCpuPercentOfLogicalProcessors = $targetCpuPercent
                systemCpuStatus = $systemCpu.status
                systemCpuPercent = $systemCpu.percent
                systemCpuReason = $systemCpu.reason
                targetWorkingSetBytes = $currentSnapshot.workingSetBytes
                targetPrivateBytes = $currentSnapshot.privateBytes
                gpuSystemStatus = $gpu.system.status
                gpuSystemMaxEnginePercent = $gpu.system.maxEnginePercent
                gpuSystemRawMaxEnginePercent = $gpu.system.rawMaxEnginePercent
                gpuSystemCappedTo100 = $gpu.system.cappedTo100
                gpuSystemEngineSampleCount = $gpu.system.engineSampleCount
                gpuSystemReason = $gpu.system.reason
                gpuTargetStatus = $gpu.target.status
                gpuTargetMaxEnginePercent = $gpu.target.maxEnginePercent
                gpuTargetMatchedEngineCount = $gpu.target.matchedEngineCount
                gpuTargetEngineSampleCount = $gpu.target.engineSampleCount
                gpuTargetReason = $gpu.target.reason
            })

            $previousSnapshot = $currentSnapshot
            $elapsedAfterSampleMs = $captureClock.ElapsedMilliseconds
            if ($elapsedAfterSampleMs -ge $durationMs) {
                break
            }
            while ($nextBoundaryMs -le $elapsedAfterSampleMs -and $nextBoundaryMs -lt $durationMs) {
                $nextBoundaryMs += $intervalMs
            }
            if ($nextBoundaryMs -gt $durationMs) {
                $nextBoundaryMs = $durationMs
            }
        }
    }

    $collectionFinishedAt = [DateTimeOffset]::UtcNow
    if ($captureStatus -eq 'complete' -and $samples.Count -gt 0) {
        $captureEndedAt = $lastTargetSnapshotAt
    }
    else {
        $captureEndedAt = $collectionFinishedAt
    }
    $null = $captureClock.Stop()

    $powerAtCaptureEnd = Get-PowerModeSnapshot
    $schemeChanged = $null
    $overlayChanged = $null
    $sourceChanged = $null
    if ($powerAtCaptureStart.status -eq 'measured' -and $powerAtCaptureEnd.status -eq 'measured') {
        $schemeChanged =
            $powerAtCaptureStart.schemeGuid -ne $powerAtCaptureEnd.schemeGuid
    }
    if ($powerAtCaptureStart.windowsPowerMode.status -eq 'measured' -and
        $powerAtCaptureEnd.windowsPowerMode.status -eq 'measured') {
        $startOverlay = $powerAtCaptureStart.windowsPowerMode
        $endOverlay = $powerAtCaptureEnd.windowsPowerMode
        $overlayChanged = (
            $startOverlay.acPowerModeGuid -ne $endOverlay.acPowerModeGuid -or
            $startOverlay.dcPowerModeGuid -ne $endOverlay.dcPowerModeGuid
        )
    }
    if ($null -ne $powerAtCaptureStart.powerSource.source -and
        $null -ne $powerAtCaptureEnd.powerSource.source) {
        $sourceChanged =
            $powerAtCaptureStart.powerSource.source -ne $powerAtCaptureEnd.powerSource.source
    }
    if ($schemeChanged -eq $true -or $overlayChanged -eq $true -or $sourceChanged -eq $true) {
        $powerChangedDuringCapture = $true
    }
    elseif ($schemeChanged -eq $false -or $overlayChanged -eq $false -or $sourceChanged -eq $false) {
        $powerChangedDuringCapture = $false
    }
    else {
        $powerChangedDuringCapture = $null
    }

    if ($null -eq $powerChangedDuringCapture) {
        $powerModeStatus = 'unavailable'
        $powerModeReason =
            'Power mode could not be measured both before and after capture.'
    }
    elseif ($powerChangedDuringCapture) {
        $powerModeStatus = 'changed'
        $powerModeReason = 'Power scheme, Windows power mode overlay, or power source changed during capture.'
    }
    else {
        $powerModeStatus = 'measured'
        $powerModeReason = $null
    }

    $presentMonCompletion = Complete-PresentMonProcess `
        -Process $presentMonRun.process `
        -GraceSeconds 10

    $presentMonSummary = Read-PresentMonSummary `
        -CsvPath $presentMonCsvPath `
        -TargetPid $TargetProcessId

    $presentMonStatus = $presentMonSummary.status
    $presentMonReason = $presentMonSummary.reason
    if ($presentMonDiscovery.status -ne 'available') {
        $presentMonStatus = 'unavailable'
        $presentMonReason = $presentMonDiscovery.reason
    }
    elseif ($presentMonRun.status -ne 'running') {
        $presentMonStatus = 'unavailable'
        $presentMonReason = $presentMonRun.reason
    }
    elseif ($presentMonSummary.status -eq 'measured' -and $presentMonCompletion.timedOut) {
        $presentMonReason =
            'Frame rows were parsed, but the PresentMon helper had to be terminated: ' +
            $presentMonCompletion.reason
    }

    $powerCsvSummary = Read-PowerCsvSummary `
        -Path $RequestedPowerCsvPath `
        -WindowStartUtc $captureStartedAt `
        -WindowEndUtc $captureEndedAt `
        -TimestampColumn $RequestedPowerTimestampColumn `
        -WattsColumn $RequestedPowerWattsColumn

    $targetCpuValues = @()
    $systemCpuValues = @()
    $systemGpuValues = @()
    $targetGpuValues = @()
    $workingSetValues = @()
    $privateBytesValues = @()
    $totalCpuSeconds = 0.0
    $totalElapsedSeconds = 0.0
    $targetGpuMeasuredSamples = 0
    $systemGpuMeasuredSamples = 0
    $systemCpuMeasuredSamples = 0

    foreach ($sample in $samples) {
        $targetCpuValues += $sample.targetCpuPercentOfLogicalProcessors
        $workingSetValues += $sample.targetWorkingSetBytes
        $privateBytesValues += $sample.targetPrivateBytes
        $totalCpuSeconds += [double]$sample.targetCpuCoreSeconds
        $totalElapsedSeconds += [double]$sample.intervalSeconds

        if ($sample.systemCpuStatus -eq 'measured') {
            $systemCpuMeasuredSamples++
            $systemCpuValues += $sample.systemCpuPercent
        }
        if ($sample.gpuSystemStatus -eq 'measured') {
            $systemGpuMeasuredSamples++
            $systemGpuValues += $sample.gpuSystemMaxEnginePercent
        }
        if ($sample.gpuTargetStatus -eq 'measured') {
            $targetGpuMeasuredSamples++
            $targetGpuValues += $sample.gpuTargetMaxEnginePercent
        }
    }

    $targetCpuSummary = Get-NumericSummary -Values $targetCpuValues
    if ($samples.Count -gt 0) {
        $targetCpuSummary['weightedMeanTargetCpuPercentOfLogicalProcessors'] =
            Get-CpuPercent `
                -CpuSeconds $totalCpuSeconds `
                -ElapsedSeconds $totalElapsedSeconds `
                -LogicalProcessorCount $logicalProcessorCount
    }
    else {
        $targetCpuSummary['weightedMeanTargetCpuPercentOfLogicalProcessors'] = $null
    }
    if ($captureStatus -ne 'complete' -and $samples.Count -gt 0) {
        $targetCpuSummary['status'] = 'partial'
        $targetCpuSummary['reason'] = $captureStopReason
    }
    elseif ($samples.Count -eq 0) {
        $targetCpuSummary['status'] = 'unavailable'
        $targetCpuSummary['reason'] = $captureStopReason
    }
    else {
        $targetCpuSummary['reason'] = $null
    }

    if ($systemCpuMeasuredSamples -eq 0) {
        $systemCpuSummary = [ordered]@{
            status = 'unavailable'
            reason = 'PerfOS_Processor(_Total) was unavailable for every sample.'
            measuredSamples = 0
            percent = $null
        }
    }
    else {
        $systemCpuSummary = [ordered]@{
            status = $(if ($systemCpuMeasuredSamples -lt $samples.Count) { 'partial' } else { 'measured' })
            reason = $(if ($systemCpuMeasuredSamples -lt $samples.Count) {
                'Some system CPU samples were unavailable.'
            }
            else {
                $null
            })
            measuredSamples = $systemCpuMeasuredSamples
            percent = Get-NumericSummary -Values $systemCpuValues
        }
    }

    if ($systemGpuMeasuredSamples -eq 0) {
        $systemGpuSummary = [ordered]@{
            status = 'unavailable'
            reason = 'GPU Engine utilization was unavailable for every sample.'
            measuredSamples = 0
            maxEnginePercent = $null
        }
    }
    else {
        $systemGpuSummary = [ordered]@{
            status = $(if ($systemGpuMeasuredSamples -lt $samples.Count) { 'partial' } else { 'measured' })
            reason = $(if ($systemGpuMeasuredSamples -lt $samples.Count) {
                'Some system GPU samples were unavailable.'
            }
            else {
                $null
            })
            measuredSamples = $systemGpuMeasuredSamples
            maxEnginePercent = Get-NumericSummary -Values $systemGpuValues
        }
    }

    if ($targetGpuMeasuredSamples -eq 0) {
        $targetGpuSummary = [ordered]@{
            status = 'unavailable'
            reason = 'No GPU Engine utilization sample matched the target PID.'
            measuredSamples = 0
            maxEnginePercent = $null
        }
    }
    else {
        $targetGpuSummary = [ordered]@{
            status = $(if ($targetGpuMeasuredSamples -lt $samples.Count) { 'partial' } else { 'measured' })
            reason = $(if ($targetGpuMeasuredSamples -lt $samples.Count) {
                'Some target GPU samples were unavailable; unavailable samples were not treated as zero.'
            }
            else {
                $null
            })
            measuredSamples = $targetGpuMeasuredSamples
            maxEnginePercent = Get-NumericSummary -Values $targetGpuValues
        }
    }

    $targetAliveAtEnd = $false
    try {
        $targetProcess.Refresh()
        $targetAliveAtEnd = -not $targetProcess.HasExited
    }
    catch {
        $targetAliveAtEnd = $false
    }
    $targetIdentity['aliveAtCaptureEnd'] = $targetAliveAtEnd

    $sampleRows = @()
    foreach ($sample in $samples) {
        $sampleRows += [pscustomobject]$sample
    }
    $samplesCsvPath = Join-Path $outputDirectory 'samples.csv'
    if ($sampleRows.Count -gt 0) {
        $sampleCsvText = ($sampleRows | ConvertTo-Csv -NoTypeInformation) -join [Environment]::NewLine
    }
    else {
        $sampleCsvText =
            '"sampleIndex","timestampUtc","collectedAtUtc","intervalSeconds","targetCpuCoreSeconds","targetCpuPercentOfLogicalProcessors","systemCpuStatus","systemCpuPercent","systemCpuReason","targetWorkingSetBytes","targetPrivateBytes","gpuSystemStatus","gpuSystemMaxEnginePercent","gpuSystemRawMaxEnginePercent","gpuSystemCappedTo100","gpuSystemEngineSampleCount","gpuSystemReason","gpuTargetStatus","gpuTargetMaxEnginePercent","gpuTargetMatchedEngineCount","gpuTargetEngineSampleCount","gpuTargetReason"'
    }
    Write-Utf8NoBom -Path $samplesCsvPath -Content ($sampleCsvText + [Environment]::NewLine)

    $presentMonStdoutRelative = $null
    $presentMonStderrRelative = $null
    $presentMonCsvRelative = $null
    if (Test-Path -LiteralPath $presentMonStdoutPath -PathType Leaf) {
        $presentMonStdoutRelative = 'presentmon.stdout.txt'
    }
    if (Test-Path -LiteralPath $presentMonStderrPath -PathType Leaf) {
        $presentMonStderrRelative = 'presentmon.stderr.txt'
    }
    if (Test-Path -LiteralPath $presentMonCsvPath -PathType Leaf) {
        $presentMonCsvRelative = 'presentmon.csv'
    }

    $notes = @(
        'The collector accepts an existing GUI process PID and does not launch, stop, or choose a GUI framework.',
        'Target CPU percentage is normalized to all logical processors: process CPU time divided by wall elapsed time and logical processor count.',
        'System GPU utilization sums Utilization Percentage per physical engine, then reports the busiest engine clamped to 100. Target GPU utilization reports the busiest matching pid_<PID>_ engine.',
        'Unavailable GPU Engine rows are recorded as unavailable rather than zero.',
        'PresentMon MsBetweenPresents and FrameTime are frame-cadence metrics, not GPU execution time.',
        'Whole-machine power is accepted only from the explicitly supplied external CSV.',
        'Windows power mode overlay values are best-effort reads from the local power schemes registry key and are marked unavailable when absent.'
    )

    $report = [ordered]@{
        schemaVersion = $script:GuiBenchSchemaVersion
        generatedAtUtc = [DateTimeOffset]::UtcNow.ToString('o')
        tool = [ordered]@{
            name = 'Invoke-GuiBench.ps1'
            version = $script:GuiBenchToolVersion
            powershellVersion = $PSVersionTable.PSVersion.ToString()
            frameworkSelection = 'not_performed'
        }
        collection = [ordered]@{
            status = $captureStatus
            reason = $captureStopReason
            outputDirectory = $outputDirectory
            startedAtUtc = $collectorStartedUtc.ToString('o')
            warmupSeconds = $Warmup
            requestedDurationSeconds = $CaptureDurationSeconds
            requestedSampleIntervalSeconds = $IntervalSeconds
            captureStartedAtUtc = $captureStartedAt.ToString('o')
            captureEndedAtUtc = $captureEndedAt.ToString('o')
            collectorFinishedAtUtc = $collectionFinishedAt.ToString('o')
            actualCaptureSeconds = $captureEndedAt.Subtract($captureStartedAt).TotalSeconds
            postCaptureCollectionSeconds = $collectionFinishedAt.Subtract($captureEndedAt).TotalSeconds
            sampleCount = $samples.Count
            logicalProcessorCount = $logicalProcessorCount
        }
        target = $targetIdentity
        hardware = $hardware
        powerMode = [ordered]@{
            status = $powerModeStatus
            reason = $powerModeReason
            changedDuringCapture = $powerChangedDuringCapture
            activeSchemeChanged = $schemeChanged
            windowsPowerModeChanged = $overlayChanged
            powerSourceChanged = $sourceChanged
            captureStartUtc = $captureStartedAt.ToUniversalTime().ToString('o')
            captureEndUtc = $captureEndedAt.ToUniversalTime().ToString('o')
            atCaptureStart = $powerAtCaptureStart
            atCaptureEnd = $powerAtCaptureEnd
        }
        runtime = [ordered]@{
            cpu = [ordered]@{
                target = $targetCpuSummary
                system = $systemCpuSummary
                definitions = [ordered]@{
                    targetUnit = 'percent of all logical processor capacity (0-100)'
                    systemSource = 'Win32_PerfFormattedData_PerfOS_Processor(_Total).PercentProcessorTime'
                }
            }
            gpu = [ordered]@{
                system = $systemGpuSummary
                target = $targetGpuSummary
                definitions = [ordered]@{
                    metric = 'GPU Engine Utilization Percentage; system is busiest engine after summing across processes and clamping to 100'
                    systemScope = 'all GPU Engine instances grouped by engine identity with pid_<N>_ removed'
                    targetScope = 'maximum Utilization Percentage among GPU Engine instances whose Name starts with pid_<PID>_'
                }
            }
            memory = [ordered]@{
                targetWorkingSetBytes = Get-NumericSummary -Values $workingSetValues
                targetPrivateBytes = Get-NumericSummary -Values $privateBytesValues
            }
            presentMon = [ordered]@{
                status = $presentMonStatus
                reason = $presentMonReason
                requested = $presentMonDiscovery.requested
                executablePath = $presentMonDiscovery.executablePath
                argumentStyle = $presentMonStyleInfo.style
                argumentStyleSource = $presentMonStyleInfo.source
                argumentStyleReason = $presentMonStyleInfo.reason
                arguments = @($presentMonRun.arguments)
                rawCsv = $presentMonCsvRelative
                exitCode = $presentMonCompletion.exitCode
                timedOut = $presentMonCompletion.timedOut
                terminatedByScript = $presentMonCompletion.terminatedByScript
                completionReason = $presentMonCompletion.reason
                validFrameCount = $presentMonSummary.validFrameCount
                invalidFrameCount = $presentMonSummary.invalidFrameCount
                targetRowCount = $presentMonSummary.targetRowCount
                droppedFlagCount = $presentMonSummary.droppedFlagCount
                durationSeconds = $presentMonSummary.durationSeconds
                effectiveFramesPerSecond = $presentMonSummary.effectiveFramesPerSecond
                frameTime = $presentMonSummary.frameTime
                frameTimeColumn = $presentMonSummary.frameTimeColumn
                interpretation = $presentMonSummary.interpretation
            }
            wholeMachinePower = $powerCsvSummary
            samples = @($samples.ToArray())
        }
        artifacts = [ordered]@{
            reportJson = 'report.json'
            samplesCsv = 'samples.csv'
            presentMonCsv = $presentMonCsvRelative
            presentMonStdout = $presentMonStdoutRelative
            presentMonStderr = $presentMonStderrRelative
        }
        notes = $notes
    }

    $reportPath = Join-Path $outputDirectory 'report.json'
    $reportJson = $report | ConvertTo-Json -Depth 12
    Write-Utf8NoBom -Path $reportPath -Content ($reportJson + [Environment]::NewLine)

    return [pscustomobject]@{
        ReportPath = $reportPath
        SamplesCsvPath = $samplesCsvPath
        OutputDirectory = $outputDirectory
        CollectionStatus = $captureStatus
        Report = $report
    }
}

if ($MyInvocation.InvocationName -ne '.') {
    $result = Invoke-GuiBenchCollection `
        -TargetProcessId $ProcessId `
        -RequestedOutputDirectory $OutputDirectory `
        -CaptureDurationSeconds $DurationSeconds `
        -IntervalSeconds $SampleIntervalSeconds `
        -Warmup $WarmupSeconds `
        -RequestedPresentMonPath $PresentMonPath `
        -RequestedPresentMonStyle $PresentMonStyle `
        -RequestedPowerCsvPath $PowerCsvPath `
        -RequestedPowerTimestampColumn $PowerTimestampColumn `
        -RequestedPowerWattsColumn $PowerWattsColumn

    Write-Output $result.ReportPath
    if ($result.CollectionStatus -ne 'complete') {
        throw "Capture ended with status '$($result.CollectionStatus)'. Report: $($result.ReportPath)"
    }
}
