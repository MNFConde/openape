[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][ValidateNotNullOrEmpty()][string]$BinDir,
    [string]$OutputDirectory = '',
    [switch]$VerifyEditor,
    [switch]$VerifyWorkspace,
    [switch]$VerifyAssist,
    [switch]$VerifyAssistScript,
    [switch]$VerifyArchive,
    [switch]$VerifyAdvanced,
    [switch]$VerifyTimeline
)
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
if ($VerifyAssistScript) { $VerifyAssist = $true }
if ($VerifyAssist -and ($VerifyEditor -or $VerifyAdvanced -or $VerifyWorkspace -or $VerifyTimeline)) { throw 'VerifyAssist requires a separate demo session' }
if ($VerifyEditor) { $VerifyWorkspace = $true }
if ($VerifyAdvanced) { $VerifyWorkspace = $true }
$script:utf8 = New-Object System.Text.UTF8Encoding($false)
$script:log = $null; $script:listener = $null; $script:ui = $null; $script:win = [IntPtr]::Zero
$script:daemonPath = $null; $script:occupied = $null; $script:tracked = @(); $script:saved = @{}
function Log([string]$Message, [string]$Level = 'INFO') {
    $line = '[{0}] [{1}] {2}' -f [DateTime]::UtcNow.ToString('o'), $Level, $Message; Write-Host $line
    if ($script:log) { [IO.File]::AppendAllText($script:log, $line + [Environment]::NewLine, $script:utf8) }
}
function PathEq([string]$Actual, [string]$Expected) {
    if ([string]::IsNullOrWhiteSpace($Actual)) { return $false };
    try { return [IO.Path]::GetFullPath($Actual) -ieq [IO.Path]::GetFullPath($Expected) } catch { return $false }
}
function Ticks($Process) { ([datetime]$Process.CreationDate).ToUniversalTime().Ticks }
function Record($Process) { [pscustomobject]@{ Id = [int]$Process.ProcessId; Ticks = (Ticks $Process); Path = [string]$Process.ExecutablePath } }
function Same($Left, $Right) { $Left.Id -eq $Right.Id -and $Left.Ticks -eq $Right.Ticks -and (PathEq $Left.Path $Right.Path) }
function Proc([int]$Id, [string]$Path) {
    $process = Get-CimInstance Win32_Process -Filter "ProcessId = $Id" -ErrorAction SilentlyContinue | Select-Object -First 1; if ($process -and (PathEq ([string]$process.ExecutablePath) $Path)) { $process }
}
function Children([int]$ParentId, [string]$DaemonPath) {
    @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $ParentId AND Name = 'openaped.exe'" -ErrorAction SilentlyContinue |
        Where-Object { PathEq ([string]$_.ExecutablePath) $DaemonPath } | ForEach-Object { Record $_ })
}
function Alive($Item) { $process = Proc $Item.Id $Item.Path; $process -and (Same $Item (Record $process)) }
function Track($Item) { if (-not @($script:tracked | Where-Object { Same $_ $Item }).Count) { $script:tracked += $Item } }
function StopOwned($Item) {
    if (-not (Alive $Item)) { return $false }
    $process = [Diagnostics.Process]::GetProcessById($Item.Id)
    try { if ($process.HasExited -or [Math]::Abs($process.StartTime.ToUniversalTime().Ticks - $Item.Ticks) -gt 1e7) { return $false }
        $process.Kill(); $process.WaitForExit(5000) } catch { return $false } finally { $process.Dispose() }
}
function Health([int]$Port) {
    $response = $null; try { $request = [Net.HttpWebRequest]::Create("http://127.0.0.1:$Port/healthz")
        $request.Proxy = $null; $request.Timeout = 1000; $request.ReadWriteTimeout = 1000; $response = $request.GetResponse(); return ([int]$response.StatusCode -ge 200 -and [int]$response.StatusCode -lt 300) }
    catch { return $false } finally { if ($response) { $response.Close() } }
}
function WaitHealthy([int]$ParentId, [int]$OldPid = 0) {
    $deadline = [DateTime]::UtcNow.AddSeconds(30); do {
        $script:ui.Refresh(); if ($script:ui.HasExited) { throw "UI PID $ParentId exited before sidecar became healthy" }
        foreach ($item in Children $ParentId $script:daemonPath) {
            Track $item; if ($item.Id -eq $OldPid) { continue }
            foreach ($connection in @(Get-NetTCPConnection -State Listen -OwningProcess $item.Id -ErrorAction SilentlyContinue)) {
                $port = [int]$connection.LocalPort
                if ([string]$connection.LocalAddress -notin @('127.0.0.1', '0.0.0.0', '::1', '::') -or
                    $port -eq $script:occupied -or -not (Health $port)) { continue }
                $again = Proc $item.Id $item.Path
                if ($again -and (Same $item (Record $again))) { return [pscustomobject]@{ Record = $item; Port = $port } }
            }
        }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "No healthy openaped.exe child (old PID $OldPid) under UI PID $ParentId"
}
function Add-WindowHelper {
    if ($null -ne ('SmokeWindow' -as [type])) { return }; Add-Type -AssemblyName System.Drawing; Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public static class SmokeWindow {
    private delegate bool EnumProc(IntPtr window, IntPtr parameter);
    [StructLayout(LayoutKind.Sequential)] private struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] private static extern bool EnumWindows(EnumProc callback, IntPtr parameter); [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window); [DllImport("user32.dll")] private static extern bool IsWindow(IntPtr window);
    [DllImport("user32.dll")] private static extern IntPtr GetWindow(IntPtr window, uint command); [DllImport("user32.dll")] private static extern bool GetWindowRect(IntPtr window, out Rect rectangle);
    [DllImport("user32.dll")] private static extern bool GetClientRect(IntPtr window, out Rect rectangle); [DllImport("user32.dll")] private static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
    [DllImport("user32.dll")] private static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] private static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr wParam, IntPtr lParam, uint flags, uint timeout, out IntPtr result); [DllImport("user32.dll", EntryPoint = "PostMessageW", ExactSpelling = true)] private static extern bool PostMessage(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);
    public static IntPtr Find(int processId) {
        IntPtr best = IntPtr.Zero; long bestArea = 0;
        EnumWindows(delegate(IntPtr window, IntPtr parameter) {
            uint ownerProcessId; GetWindowThreadProcessId(window, out ownerProcessId);
            if ((int)ownerProcessId != processId || !IsWindowVisible(window) || GetWindow(window, 4) != IntPtr.Zero) { return true; }
            Rect rectangle; if (GetWindowRect(window, out rectangle)) { long area = (long)Math.Max(0, rectangle.Right - rectangle.Left) * Math.Max(0, rectangle.Bottom - rectangle.Top); if (area > bestArea) { best = window; bestArea = area; } }
            return true;
        }, IntPtr.Zero);
        return best;
    }
    public static bool Owned(IntPtr window, int processId) {
        if (window == IntPtr.Zero || !IsWindow(window)) { return false; }
        uint ownerProcessId; GetWindowThreadProcessId(window, out ownerProcessId); return (int)ownerProcessId == processId;
    }
    [StructLayout(LayoutKind.Sequential)] private struct RowPoint { public int X,Y; }
    [DllImport("user32.dll")] private static extern bool ClientToScreen(IntPtr window, ref RowPoint point);
    public static int ClientTop(IntPtr window) {
        RowPoint origin = new RowPoint();
        if (!ClientToScreen(window, ref origin)) throw new Exception("ClientToScreen failed");
        return origin.Y;
    }
    public static int[] LocalPoint(IntPtr window, int x, int y) {
        RowPoint origin = new RowPoint();
        if (!ClientToScreen(window, ref origin)) throw new Exception("ClientToScreen failed");
        return new int[] {x-origin.X,y-origin.Y};
    }
    public static int[] ClientSize(IntPtr window) { Rect rectangle; return GetClientRect(window, out rectangle) ? new int[] { rectangle.Right, rectangle.Bottom } : new int[0]; }
    public static bool Hover(IntPtr window, int x, int y) {
        Rect bounds;
        return GetClientRect(window, out bounds) && x >= 0 && y >= 0 && x < bounds.Right && y < bounds.Bottom
            && PostMessage(window, 0x0200, IntPtr.Zero, MousePoint(x, y));
    }
    public static bool Capture(IntPtr window, IntPtr dc) { return PrintWindow(window, dc, 3); }
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr window);
    public static void DpiAware() { SetThreadDpiAwarenessContext(new IntPtr(-4)); }
    public static bool Responsive(IntPtr window) { IntPtr result; return SendMessageTimeout(window, 0, IntPtr.Zero, IntPtr.Zero, 3, 1000, out result) != IntPtr.Zero; }
    public static bool Close(IntPtr window) { return PostMessage(window, 0x0010, IntPtr.Zero, IntPtr.Zero); }
    public static bool Click(IntPtr window, int x, int y) {
        IntPtr point = new IntPtr((y << 16) | (x & 0xFFFF));
        return PostMessage(window, 0x0200, IntPtr.Zero, point) && PostMessage(window, 0x0201, new IntPtr(1), point) && PostMessage(window, 0x0202, IntPtr.Zero, point);
    }
    public static bool Key(IntPtr window, int key) {
        return PostMessage(window, 0x0100, new IntPtr(key), new IntPtr(1)) && PostMessage(window, 0x0101, new IntPtr(key), new IntPtr(1));
    }
    public static bool Char(IntPtr window, int character) { return PostMessage(window, 0x0102, new IntPtr(character), new IntPtr(1)); }
    [StructLayout(LayoutKind.Sequential)] private struct MonitorInfo { public int Size; public Rect Monitor; public Rect Work; public uint Flags; }
    private delegate bool MonitorProc(IntPtr monitor, IntPtr dc, ref Rect rectangle, IntPtr data);
    [DllImport("user32.dll")] private static extern bool EnumDisplayMonitors(IntPtr dc, IntPtr clip, MonitorProc callback, IntPtr data);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern bool GetMonitorInfo(IntPtr monitor, ref MonitorInfo info);
    [DllImport("user32.dll", EntryPoint = "MoveWindow", SetLastError = true)] private static extern bool MoveWindowNative(IntPtr window, int x, int y, int width, int height, bool repaint);
    private static IntPtr MousePoint(int x, int y) { return new IntPtr((y << 16) | (x & 0xFFFF)); }
    public static int[][] Displays() {
        List<int[]> result = new List<int[]>();
        EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, delegate(IntPtr monitor, IntPtr dc, ref Rect rectangle, IntPtr data) {
            MonitorInfo info = new MonitorInfo(); info.Size = Marshal.SizeOf(typeof(MonitorInfo));
            if (GetMonitorInfo(monitor, ref info)) { result.Add(new int[] { info.Monitor.Left, info.Monitor.Top, info.Monitor.Right, info.Monitor.Bottom, (info.Flags & 1) != 0 ? 1 : 0 }); }
            return true;
        }, IntPtr.Zero);
        return result.ToArray();
    }
    public static int[] WindowBounds(IntPtr window) { Rect rectangle; return GetWindowRect(window, out rectangle) ? new int[] { rectangle.Left, rectangle.Top, rectangle.Right, rectangle.Bottom } : new int[0]; }
    public static bool MoveWindow(IntPtr window, int x, int y, int width, int height) { return MoveWindowNative(window, x, y, width, height, true); }
    public static bool Drag(IntPtr window, int fromX, int fromY, int toX, int toY) {
        IntPtr start = MousePoint(fromX, fromY);
        if (!PostMessage(window, 0x0200, IntPtr.Zero, start) || !PostMessage(window, 0x0201, new IntPtr(1), start)) { return false; }
        const int steps = 12;
        for (int index = 1; index <= steps; index++) {
            int x = fromX + (toX - fromX) * index / steps;
            int y = fromY + (toY - fromY) * index / steps;
            if (!PostMessage(window, 0x0200, new IntPtr(1), MousePoint(x, y))) { return false; }
            System.Threading.Thread.Sleep(30);
        }
        return PostMessage(window, 0x0202, IntPtr.Zero, MousePoint(toX, toY));
    }
}
'@
}
function Read-Audit([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return }
    foreach ($line in [IO.File]::ReadLines($Path)) {
        if ($line.Trim()) { $line | ConvertFrom-Json }
    }
}
function JsonField($Entry, [string]$Name) {
    $property = $Entry.PSObject.Properties[$Name]
    if ($property) { return [string]$property.Value }
    return ''
}
function JsonProperty($Entry, [string]$Name) {
    if ($null -eq $Entry) { return $null }
    $property = $Entry.PSObject.Properties[$Name]
    if ($property) { return $property.Value }
    return $null
}
function JsonItems($Container) {
    $items = JsonProperty $Container 'items'
    if ($null -eq $items) { return @() }
    return @($items)
}
function Invoke-OpenApeCommand([string]$Executable, [int]$Port, [string]$CommandName) {
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = $Executable
    $info.Arguments = '--json --via-daemon=http://127.0.0.1:{0} {1}' -f $Port, $CommandName
    $info.WorkingDirectory = Split-Path -Parent $Executable
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.StandardOutputEncoding = New-Object System.Text.UTF8Encoding($false)
    $info.StandardErrorEncoding = New-Object System.Text.UTF8Encoding($false)
    $process = New-Object Diagnostics.Process
    $process.StartInfo = $info
    try {
        [void]$process.Start()
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        $process.WaitForExit()
        return [pscustomobject]@{
            ExitCode = [int]$process.ExitCode
            Stdout = $stdout.Result
            Stderr = $stderr.Result
        }
    } finally {
        $process.Dispose()
    }
}
function Convert-OpenApeJson([string]$Text, [string]$CommandName) {
    try {
        return ($Text | ConvertFrom-Json -ErrorAction Stop)
    } catch {
        throw "openape $CommandName did not return JSON: $($_.Exception.Message)"
    }
}
function Invoke-OpenApeJson([string]$Executable, [int]$Port, [string]$CommandName) {
    $result = Invoke-OpenApeCommand $Executable $Port $CommandName
    if ($result.ExitCode -ne 0) {
        $detail = @($result.Stdout, $result.Stderr) -join ' '
        throw "openape $CommandName failed with exit code $($result.ExitCode): $detail"
    }
    return Convert-OpenApeJson $result.Stdout $CommandName
}
function Resolve-SmokeInput([string]$BinRoot, [string]$Name, [string]$RepositoryRelativePath) {
    $root = Split-Path -Parent $PSScriptRoot
    $packaged = Join-Path (Join-Path $BinRoot 'demo') $Name
    $source = Join-Path $root $RepositoryRelativePath
    foreach ($candidate in @($packaged, $source)) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return [IO.Path]::GetFullPath($candidate) }
    }
    throw "Missing $Name in both $packaged and $source"
}
function Assert-VerifiedWindow($UiRecord, $DaemonRecord, [IntPtr]$Window) {
    if (-not (Alive $UiRecord)) { throw "UI PID $($UiRecord.Id) failed PID/creation/path verification" }
    if (-not (Alive $DaemonRecord)) { throw "Daemon PID $($DaemonRecord.Id) failed PID/creation/path verification" }
    if (-not [SmokeWindow]::Owned($Window, [int]$UiRecord.Id)) { throw "Window is not owned by verified UI PID $($UiRecord.Id)" }
    if (-not [SmokeWindow]::Responsive($Window)) { throw "Window did not respond for verified UI PID $($UiRecord.Id)" }
}
function Click-VerifiedWindow($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$X, [int]$Y) {
    Assert-VerifiedWindow $UiRecord $DaemonRecord $Window
    if (-not [SmokeWindow]::Click($Window, $X, $Y)) { throw "Click ($X,$Y) failed for verified UI PID $($UiRecord.Id)" }
    Start-Sleep -Milliseconds 400
}
function Get-CurvePaletteHits([string]$ImagePath) {
    $bitmap = [Drawing.Bitmap]::FromFile($ImagePath)
    try {
        $width = [int]$bitmap.Width; $height = [int]$bitmap.Height
        $scale = $width / 1320.0
        # 570 是标题色点与绘图区之间的保守分界；按同一逻辑坐标缩放。
        $left = [int][Math]::Floor(570.0 * $scale)
        $top = [int][Math]::Floor(113.0 * $scale)
        $colors = @{}
        $colors[0x60A5FA] = 0; $colors[0xFB7185] = 1; $colors[0x4ADE80] = 2; $colors[0xFBBF24] = 3
        $colors[0xC4B5FD] = 4; $colors[0x22D3EE] = 5; $colors[0xF472B6] = 6; $colors[0xCBD5E1] = 7
        $colors[0x2563EB] = 0; $colors[0xDC2626] = 1; $colors[0x16A34A] = 2; $colors[0xD97706] = 3
        $colors[0x7C3AED] = 4; $colors[0x0891B2] = 5; $colors[0xDB2777] = 6; $colors[0x4B5563] = 7
        $hits = @(0, 0, 0, 0, 0, 0, 0, 0)
        $columns = @(0, 0, 0, 0, 0, 0, 0, 0)
        $minX = @([int]::MaxValue, [int]::MaxValue, [int]::MaxValue, [int]::MaxValue,
            [int]::MaxValue, [int]::MaxValue, [int]::MaxValue, [int]::MaxValue)
        $maxX = @(-1, -1, -1, -1, -1, -1, -1, -1)
        $minY = @([int]::MaxValue, [int]::MaxValue, [int]::MaxValue, [int]::MaxValue,
            [int]::MaxValue, [int]::MaxValue, [int]::MaxValue, [int]::MaxValue)
        $maxY = @(-1, -1, -1, -1, -1, -1, -1, -1)
        $seen = New-Object 'object[]' 8
        for ($index = 0; $index -lt 8; $index++) { $seen[$index] = New-Object 'bool[]' ($width - $left) }
        for ($y = $top; $y -lt $height; $y += 2) {
            for ($x = $left; $x -lt $width; $x++) {
                $pixel = $bitmap.GetPixel($x, $y)
                $rgb = ([int]$pixel.R -shl 16) -bor ([int]$pixel.G -shl 8) -bor [int]$pixel.B
                if ($colors.ContainsKey($rgb)) {
                    $colorIndex = $colors[$rgb]
                    $hits[$colorIndex] += 1
                    if ($x -lt $minX[$colorIndex]) { $minX[$colorIndex] = $x }
                    if ($x -gt $maxX[$colorIndex]) { $maxX[$colorIndex] = $x }
                    if ($y -lt $minY[$colorIndex]) { $minY[$colorIndex] = $y }
                    if ($y -gt $maxY[$colorIndex]) { $maxY[$colorIndex] = $y }
                    $column = $x - $left
                    if (-not $seen[$colorIndex][$column]) {
                        $seen[$colorIndex][$column] = $true
                        $columns[$colorIndex] += 1
                    }
                }
            }
        }
        $plotWidth = $width - $left
        $minColumns = [int][Math]::Ceiling($plotWidth * 0.20)
        $minSpan = [int][Math]::Ceiling($plotWidth * 0.20)
        $spans = @(0, 0, 0, 0, 0, 0, 0, 0)
        $plotted = @($false, $false, $false, $false, $false, $false, $false, $false)
        $total = 0; $covered = 0
        for ($colorIndex = 0; $colorIndex -lt 8; $colorIndex++) {
            if ($columns[$colorIndex] -gt 0) { $spans[$colorIndex] = $maxX[$colorIndex] - $minX[$colorIndex] }
            $plotted[$colorIndex] = $hits[$colorIndex] -ge 8 -and $columns[$colorIndex] -ge $minColumns -and $spans[$colorIndex] -ge $minSpan
            $total += $hits[$colorIndex]
            if ($plotted[$colorIndex]) { $covered += 1 }
        }
        return [pscustomobject]@{
            Hits = $hits; Columns = $columns; Spans = $spans
            MinY = $minY; MaxY = $maxY
            Plotted = $plotted; Total = $total; Covered = $covered
        }
    } finally {
        $bitmap.Dispose()
    }
}
function Assert-AdvancedWindow($UiRecord, $DaemonRecord, [IntPtr]$Window) {
    Assert-VerifiedWindow $UiRecord $DaemonRecord $Window
    $size = [SmokeWindow]::ClientSize($Window)
    $width = if ($size.Length -eq 2) { [int]$size[0] } else { 0 }
    $height = if ($size.Length -eq 2) { [int]$size[1] } else { 0 }
    if ($width -ne 1650 -or $height -ne 1025) {
        throw "VerifyAdvanced requires an isolated 1650x1025 client window, got ${width}x${height}"
    }
}
function Click-AdvancedWindow($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$X, [int]$Y) {
    Assert-AdvancedWindow $UiRecord $DaemonRecord $Window
    if (-not [SmokeWindow]::Click($Window, $X, $Y)) { throw "Advanced click ($X,$Y) failed for verified UI PID $($UiRecord.Id)" }
    Start-Sleep -Milliseconds 400
}
function Key-AdvancedWindow($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$Key) {
    Assert-AdvancedWindow $UiRecord $DaemonRecord $Window
    if (-not [SmokeWindow]::Key($Window, $Key)) { throw "Advanced key $Key failed for verified UI PID $($UiRecord.Id)" }
    Start-Sleep -Milliseconds 150
}
function Capture-AdvancedWindow($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Path) {
    Assert-AdvancedWindow $UiRecord $DaemonRecord $Window
    [void](FrameColors $Window $Path)
}
function Assert-CurvePalette([string]$ImagePath, [int[]]$Expected, [string]$Phase) {
    $palette = Get-CurvePaletteHits $ImagePath
    $other = @()
    for ($index = 0; $index -lt 8; $index++) {
        if ($Expected -notcontains $index -and $palette.Plotted[$index]) { $other += $index }
    }
    foreach ($index in $Expected) {
        if (-not $palette.Plotted[$index]) {
            throw "$Phase expected curve color $index, columns $($palette.Columns -join '/') and spans $($palette.Spans -join '/')"
        }
    }
    if ($other.Count -ne 0) {
        throw "$Phase rendered unexpected curve colors $($other -join ','); columns $($palette.Columns -join '/')"
    }
    return $palette
}
function Assert-CurveSeparation($Palette, [string]$Phase) {
    if (-not ($Palette.MaxY[0] -lt $Palette.MinY[1] -or $Palette.MaxY[1] -lt $Palette.MinY[0])) {
        throw "$Phase expected separate vertical lanes, color0 y=$($Palette.MinY[0])..$($Palette.MaxY[0]), color1 y=$($Palette.MinY[1])..$($Palette.MaxY[1])"
    }
}
function Get-ImageRegionHash([string]$ImagePath, [int]$X, [int]$Y, [int]$Width, [int]$Height) {
    $bitmap = [Drawing.Bitmap]::FromFile($ImagePath)
    try {
        if ($X -lt 0 -or $Y -lt 0 -or $Width -le 0 -or $Height -le 0 -or
            $X + $Width -gt $bitmap.Width -or $Y + $Height -gt $bitmap.Height) {
            throw "Image region $X,$Y ${Width}x$Height is outside $($bitmap.Width)x$($bitmap.Height)"
        }
        $rectangle = [Drawing.Rectangle]::new($X, $Y, $Width, $Height)
        $crop = $bitmap.Clone($rectangle, $bitmap.PixelFormat)
        try {
            $stream = New-Object IO.MemoryStream
            try {
                $crop.Save($stream, [Drawing.Imaging.ImageFormat]::Png)
                $sha = [System.Security.Cryptography.SHA256]::Create()
                try {
                    return ([BitConverter]::ToString($sha.ComputeHash($stream.ToArray()))).Replace('-', '')
                } finally {
                    $sha.Dispose()
                }
            } finally {
                $stream.Dispose()
            }
        } finally {
            $crop.Dispose()
        }
    } finally {
        $bitmap.Dispose()
    }
}
function Get-AdvancedMetrics([string]$CliPath, [int]$Port, [string]$Phase) {
    $metrics = Invoke-OpenApeJson $CliPath $Port 'metrics'
    $frames = [int64](JsonField $metrics 'daq_frames_total')
    $dropped = [int64](JsonField $metrics 'dropped_frames_total')
    if ($dropped -ne 0) { throw "$Phase dropped $dropped DAQ frames" }
    return [pscustomobject]@{ Frames = $frames; Dropped = $dropped }
}
function Read-LeUInt32([byte[]]$Bytes, [int64]$Offset) {
    if ($Offset -lt 0 -or $Offset + 4 -gt $Bytes.Length) { throw "MF4 uint32 read out of range at $Offset" }
    return [BitConverter]::ToUInt32($Bytes, [int]$Offset)
}
function Read-LeUInt64([byte[]]$Bytes, [int64]$Offset) {
    if ($Offset -lt 0 -or $Offset + 8 -gt $Bytes.Length) { throw "MF4 uint64 read out of range at $Offset" }
    return [BitConverter]::ToUInt64($Bytes, [int]$Offset)
}
function Read-LeDouble([byte[]]$Bytes, [int64]$Offset) {
    if ($Offset -lt 0 -or $Offset + 8 -gt $Bytes.Length) { throw "MF4 double read out of range at $Offset" }
    return [BitConverter]::ToDouble($Bytes, [int]$Offset)
}
function Get-Mf4Block([byte[]]$Bytes, [int64]$Offset, [string]$Expected) {
    if ($Offset -lt 0 -or $Offset + 24 -gt $Bytes.Length) { throw "MF4 block header out of range at $Offset" }
    $signature = [Text.Encoding]::ASCII.GetString($Bytes, [int]$Offset, 4)
    if ($signature -cne $Expected) { throw "MF4 expected $Expected at $Offset, got $signature" }
    $length = [int64](Read-LeUInt64 $Bytes ($Offset + 8))
    $links = [int64](Read-LeUInt64 $Bytes ($Offset + 16))
    if ($length -lt 24 -or $links -gt 1024) { throw "MF4 invalid $Expected header at $Offset" }
    $header = [int64](24 + 8 * $links)
    if ($header -gt $length -or $Offset + $length -gt $Bytes.Length) { throw "MF4 invalid $Expected size at $Offset" }
    return [pscustomobject]@{
        Offset = $Offset; Length = $length; Links = [int]$links
        DataOffset = [int64]($Offset + $header); DataLength = [int64]($length - $header)
    }
}
function Get-Mf4Link($Block, [byte[]]$Bytes, [int]$Index) {
    if ($Index -lt 0 -or $Index -ge $Block.Links) { throw "MF4 link $Index missing from block at $($Block.Offset)" }
    return [int64](Read-LeUInt64 $Bytes ($Block.Offset + 24 + [int64]8 * $Index))
}
function Read-Mf4TextBlock([byte[]]$Bytes, [int64]$Offset) {
    if ($Offset -eq 0) { return '' }
    $tx = Get-Mf4Block $Bytes $Offset '##TX'
    return [Text.Encoding]::UTF8.GetString($Bytes, [int]$tx.DataOffset, [int]$tx.DataLength).TrimEnd([char[]]@([char]0))
}
function Read-Mf4Events([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "Missing MF4 file: $Path" }
    $bytes = [IO.File]::ReadAllBytes($Path)
    if ($bytes.Length -lt 64) { throw "MF4 file is too small: $Path" }
    $hd = Get-Mf4Block $bytes 64 '##HD'
    if ($hd.Links -lt 5) { throw "MF4 HD has no event link: $Path" }
    $address = Get-Mf4Link $hd $bytes 4
    $events = @(); $visited = @{}
    while ($address -ne 0) {
        if ($visited.Count -ge 10000) { throw "MF4 event chain is too long: $Path" }
        $key = [string]$address
        if ($visited.ContainsKey($key)) { throw "MF4 event chain contains a cycle: $Path" }
        $visited[$key] = $true
        $ev = Get-Mf4Block $bytes $address '##EV'
        if ($ev.Links -lt 5 -or $ev.DataLength -lt 32) { throw "MF4 EV block is incomplete at $address in $Path" }
        $eventType = [int]$bytes[[int]$ev.DataOffset]
        $syncType = [int]$bytes[[int]($ev.DataOffset + 1)]
        $cause = [int]$bytes[[int]($ev.DataOffset + 3)]
        if ($syncType -ne 1) { throw "MF4 event at $address is not second-synchronized in $Path" }
        $syncBase = [BitConverter]::ToInt64($bytes, [int]($ev.DataOffset + 16))
        $syncFactor = Read-LeDouble $bytes ($ev.DataOffset + 24)
        if ($syncBase -lt 0 -or [double]::IsNaN($syncFactor) -or [double]::IsInfinity($syncFactor) -or $syncFactor -le 0.0) {
            throw "MF4 event at $address has an invalid time base in $Path"
        }
        $timestampUs = [int64]([Math]::Round((([double]$syncBase) * $syncFactor) * 1000000.0, [MidpointRounding]::AwayFromZero))
        if ($timestampUs -lt 0) { throw "MF4 event at $address has a negative timestamp in $Path" }
        $name = Read-Mf4TextBlock $bytes (Get-Mf4Link $ev $bytes 3)
        $comment = Read-Mf4TextBlock $bytes (Get-Mf4Link $ev $bytes 4)
        $events += [pscustomobject]@{
            TimestampUs = $timestampUs; EventType = $eventType; Cause = $cause
            Name = $name; Comment = $comment
        }
        $address = Get-Mf4Link $ev $bytes 0
    }
    return $events
}
function Read-Mf4Track([string]$Path, [string]$ExpectedId) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "Missing MF4 file: $Path" }
    $bytes = [IO.File]::ReadAllBytes($Path)
    if ($bytes.Length -lt 64) { throw "MF4 file is too small: $Path" }
    $hd = Get-Mf4Block $bytes 64 '##HD'
    if ($hd.Links -lt 1) { throw "MF4 HD has no data group: $Path" }
    $dgOffset = Get-Mf4Link $hd $bytes 0
    if ($dgOffset -eq 0) { throw "MF4 HD has no data group: $Path" }
    $dg = Get-Mf4Block $bytes $dgOffset '##DG'
    if ($dg.Links -lt 3) { throw "MF4 DG has missing links: $Path" }
    $cgOffset = Get-Mf4Link $dg $bytes 1
    $dtOffset = Get-Mf4Link $dg $bytes 2
    if ($cgOffset -eq 0 -or $dtOffset -eq 0) { throw "MF4 DG has no channel group or data: $Path" }
    $cg = Get-Mf4Block $bytes $cgOffset '##CG'
    if ($cg.Links -lt 2) { throw "MF4 CG has no channel: $Path" }
    $cnOffset = Get-Mf4Link $cg $bytes 1
    if ($cnOffset -eq 0) { throw "MF4 CG has no channel: $Path" }
    $channels = @(); $visits = 0
    while ($cnOffset -ne 0) {
        $visits += 1
        if ($visits -gt 64) { throw "MF4 channel chain is too long: $Path" }
        $cn = Get-Mf4Block $bytes $cnOffset '##CN'
        if ($cn.Links -lt 3) { throw "MF4 CN has no name link: $Path" }
        $txOffset = Get-Mf4Link $cn $bytes 2
        if ($txOffset -eq 0) { throw "MF4 CN has no name: $Path" }
        $tx = Get-Mf4Block $bytes $txOffset '##TX'
        $rawName = [Text.Encoding]::UTF8.GetString($bytes, [int]$tx.DataOffset, [int]$tx.DataLength)
        $name = $rawName.TrimEnd([char[]]@([char]0))
        if ([string]::IsNullOrEmpty($name)) { throw "MF4 channel has an empty name: $Path" }
        $dataType = [int]$bytes[[int]$cn.DataOffset + 2]
        $bitOffset = [int]$bytes[[int]$cn.DataOffset + 3]
        $byteOffset = Read-LeUInt32 $bytes ($cn.DataOffset + 4)
        $bitCount = Read-LeUInt32 $bytes ($cn.DataOffset + 8)
        if ($dataType -ne 4 -or $bitOffset -ne 0 -or $bitCount -ne 64) {
            throw "MF4 channel $name is not a 64-bit little-endian float in $Path"
        }
        $channels += [pscustomobject]@{ Name = $name; ByteOffset = [int64]$byteOffset }
        $cnOffset = Get-Mf4Link $cn $bytes 0
    }
    $timeChannels = @($channels | Where-Object { $_.Name -ceq 'time' })
    $valueChannels = @($channels | Where-Object { $_.Name -ceq $ExpectedId })
    if ($timeChannels.Count -ne 1 -or $valueChannels.Count -ne 1 -or $channels.Count -ne 2) {
        $names = @($channels | ForEach-Object { $_.Name }) -join ','
        throw "MF4 expected channels time,$ExpectedId but found $names in $Path"
    }
    $rowWidth = [int64]0
    foreach ($channel in $channels) {
        if ($channel.ByteOffset -lt 0 -or $channel.ByteOffset + 8 -gt 65536) { throw "MF4 channel offset is invalid in $Path" }
        if ($channel.ByteOffset + 8 -gt $rowWidth) { $rowWidth = $channel.ByteOffset + 8 }
    }
    $dt = Get-Mf4Block $bytes $dtOffset '##DT'
    if ($dt.DataLength -le 0 -or ($dt.DataLength % $rowWidth) -ne 0) { throw "MF4 DT data length $($dt.DataLength) does not match row width $rowWidth in $Path" }
    $rows = [int64]($dt.DataLength / $rowWidth)
    if ($rows -gt 1000000) { throw "MF4 contains an unreasonable row count $rows in $Path" }
    $times = @(); $values = @()
    $timeOffset = $timeChannels[0].ByteOffset
    $valueOffset = $valueChannels[0].ByteOffset
    for ($index = 0; $index -lt $rows; $index++) {
        $row = $dt.DataOffset + [int64]$index * $rowWidth
        $times += Read-LeDouble $bytes ($row + $timeOffset)
        $values += Read-LeDouble $bytes ($row + $valueOffset)
    }
    return [pscustomobject]@{
        Channel = $ExpectedId; Samples = $rows; Times = $times; Values = $values
    }
}
function Assert-AdvancedMf4([string]$Path, [string]$ExpectedId, [double]$MinimumValue, [double]$MaximumValue) {
    $track = Read-Mf4Track $Path $ExpectedId
    if ($track.Samples -lt 20) { throw "MF4 $ExpectedId has only $($track.Samples) samples in $Path" }
    $firstTime = [double]0; $lastTime = [double]0
    $minimum = [double]::PositiveInfinity; $maximum = [double]::NegativeInfinity
    for ($index = 0; $index -lt $track.Samples; $index++) {
        $time = [double]$track.Times[$index]; $value = [double]$track.Values[$index]
        if ([double]::IsNaN($time) -or [double]::IsInfinity($time) -or [double]::IsNaN($value) -or [double]::IsInfinity($value)) {
            throw "MF4 $ExpectedId contains a non-finite value at row $index in $Path"
        }
        if ($index -eq 0) { $firstTime = $time } else { if ($time -lt $lastTime) { throw "MF4 $ExpectedId time moved backwards at row $index in $Path" } }
        if ($value -lt $MinimumValue -or $value -gt $MaximumValue) {
            throw "MF4 $ExpectedId value $value at row $index is outside $MinimumValue..$MaximumValue in $Path"
        }
        if ($value -lt $minimum) { $minimum = $value }
        if ($value -gt $maximum) { $maximum = $value }
        $lastTime = $time
    }
    if ($lastTime -le $firstTime -or ($lastTime - $firstTime) -lt 0.1) { throw "MF4 $ExpectedId has no meaningful time span in $Path" }
    if ($maximum - $minimum -le 1.0) { throw "MF4 $ExpectedId is constant in $Path" }
    return [pscustomobject]@{
        Channel = $ExpectedId; Samples = $track.Samples; MinimumValue = $minimum
        MaximumValue = $maximum; FirstTime = $firstTime; LastTime = $lastTime
    }
}
function Assert-AdvancedManifest([string]$CaptureDir) {
    $manifestPath = Join-Path $CaptureDir 'manifest.json'
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) { throw "Missing recording manifest: $manifestPath" }
    try { $manifest = [IO.File]::ReadAllText($manifestPath) | ConvertFrom-Json -ErrorAction Stop }
    catch { throw "Invalid recording manifest $manifestPath`: $($_.Exception.Message)" }
    $topKeys = @($manifest.PSObject.Properties | ForEach-Object { $_.Name })
    if ($topKeys.Count -ne 2 -or $topKeys -cnotcontains 'schema_version' -or $topKeys -cnotcontains 'tracks') {
        throw "Recording manifest has unexpected fields: $($topKeys -join ',')"
    }
    $schema = JsonProperty $manifest 'schema_version'
    if ($null -eq $schema -or $schema -is [string] -or ([string]$schema) -cne '1') {
        throw "Recording manifest schema_version is $schema, expected 1"
    }
    $tracks = @(JsonProperty $manifest 'tracks')
    if ($tracks.Count -ne 2) { throw "Recording manifest expected 2 tracks, got $($tracks.Count)" }
    $expected = @(
        [pscustomobject]@{ Id = 'xcp:obs_flags'; Path = 'track-0.mf4' },
        [pscustomobject]@{ Id = 'xcp:obs_rpm'; Path = 'track-1.mf4' }
    )
    for ($index = 0; $index -lt 2; $index++) {
        $entry = $tracks[$index]
        $keys = @($entry.PSObject.Properties | ForEach-Object { $_.Name })
        if ($keys.Count -ne 2 -or $keys -cnotcontains 'id' -or $keys -cnotcontains 'path') {
            throw "Recording manifest track $index has unexpected fields: $($keys -join ',')"
        }
        $id = JsonField $entry 'id'; $path = JsonField $entry 'path'
        if ($id -cne $expected[$index].Id -or $path -cne $expected[$index].Path) {
            throw "Recording manifest track $index mismatch: id=$id path=$path"
        }
    }
    return [pscustomobject]@{ Path = $manifestPath; Tracks = $expected }
}
function Start-VerifiedUi([string]$Name, [string]$UiPath, [string]$UiArgs, [string]$Prefix) {
    $saved = @{}
    foreach ($variable in @('OPENAPE_PORT', 'OPENAPE_DAEMON', 'OPENAPE_UI_DIR')) {
        $saved[$variable] = [Environment]::GetEnvironmentVariable($variable, 'Process')
    }
    try {
        [Environment]::SetEnvironmentVariable('OPENAPE_PORT', [string]$script:occupied, 'Process')
        [Environment]::SetEnvironmentVariable('OPENAPE_DAEMON', $null, 'Process')
        [Environment]::SetEnvironmentVariable('OPENAPE_UI_DIR', $null, 'Process')
        $process = Start-Process -FilePath $UiPath -ArgumentList $UiArgs -WorkingDirectory (Split-Path -Parent $UiPath) `
            -RedirectStandardOutput "$Prefix.ui.stdout.log" -RedirectStandardError "$Prefix.ui.stderr.log" -PassThru
    } finally {
        foreach ($variable in @('OPENAPE_PORT', 'OPENAPE_DAEMON', 'OPENAPE_UI_DIR')) {
            [Environment]::SetEnvironmentVariable($variable, $saved[$variable], 'Process')
        }
    }
    $script:ui = $process; $script:win = [IntPtr]::Zero
    Log -Level PASS -Message "Started $Name UI PID $($process.Id) with $UiArgs"
    $deadline = [DateTime]::UtcNow.AddSeconds(5); $record = $null
    do {
        $owned = Proc $process.Id $UiPath
        if ($owned) { $record = Record $owned; break }
        $process.Refresh(); if ($process.HasExited) { throw "$Name UI PID $($process.Id) exited before ownership verification" }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    if (-not $record) { throw "$Name unable to verify UI PID $($process.Id) creation time and path" }
    $frame = WaitWindow $process.Id "$Prefix.first-frame.png"; $window = $frame.Window; $script:win = $window
    Log -Level PASS -Message "$Name rendered first frame ($($frame.Width)x$($frame.Height), $($frame.Colors) color buckets)"
    $healthy = WaitHealthy $process.Id
    Log -Level PASS -Message "$Name sidecar PID $($healthy.Record.Id), healthy port $($healthy.Port)"
    return [pscustomobject]@{
        Name = $Name; Process = $process; Ui = $record; Daemon = $healthy.Record
        Window = $window; Port = $healthy.Port
    }
}
function Stop-VerifiedUi($Phase) {
    Assert-VerifiedWindow $Phase.Ui $Phase.Daemon $Phase.Window
    if (-not [SmokeWindow]::Close($Phase.Window)) { throw "$($Phase.Name) PostMessage(WM_CLOSE) failed" }
    if (-not $Phase.Process.WaitForExit(10000)) { throw "$($Phase.Name) UI did not exit after WM_CLOSE" }
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    do {
        $children = @(Children $Phase.Process.Id $script:daemonPath)
        $alive = @($script:tracked | Where-Object { Alive $_ })
        if (-not $children.Count -and -not $alive.Count) { break }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($children.Count -or $alive.Count) { throw "$($Phase.Name) left a sidecar after its UI exited" }
    $Phase.Process.Dispose()
    $script:ui = $null; $script:win = [IntPtr]::Zero
    Log -Level PASS -Message "$($Phase.Name) exited without residual sidecar"
}
function Verify-Workspace([string]$UiPath, [string]$CliPath, [string]$Prefix, [string]$Replay, [string]$Dbc, [string]$A2l) {
    $emptyState = "$Prefix.workspace-empty-state"
    $mixedState = "$Prefix.workspace-mixed-state"
    foreach ($state in @($emptyState, $mixedState)) {
        if (Test-Path -LiteralPath $state) { throw "Workspace state directory already exists: $state" }
        [void](New-Item -ItemType Directory -Path $state)
    }

    $emptyArgs = '--state-dir "{0}"' -f $emptyState
    $empty = Start-VerifiedUi 'Workspace empty' $UiPath $emptyArgs "$Prefix.workspace-empty"
    try {
        $metrics = Invoke-OpenApeJson $CliPath $empty.Port 'metrics'
        $frames = [int64](JsonField $metrics 'daq_frames_total')
        $dropped = [int64](JsonField $metrics 'dropped_frames_total')
        if ($frames -ne 0 -or $dropped -ne 0) {
            throw "Workspace empty expected idle metrics, got frames=$frames dropped=$dropped"
        }
        $projectResult = Invoke-OpenApeCommand $CliPath $empty.Port 'project'
        if ($projectResult.ExitCode -eq 0) {
            $project = Convert-OpenApeJson $projectResult.Stdout 'project'
            $measurements = @(JsonItems (JsonProperty $project 'measurements'))
            $characteristics = @(JsonItems (JsonProperty $project 'characteristics'))
            if ($measurements.Count -ne 0 -or $characteristics.Count -ne 0) {
                throw "Workspace empty expected no project items, got $($measurements.Count) measurements and $($characteristics.Count) characteristics"
            }
        } else {
            $fault = Convert-OpenApeJson $projectResult.Stderr 'project error'
            $code = JsonField $fault 'code'
            $message = JsonField $fault 'message'
            if ([string]::IsNullOrWhiteSpace($code) -or [string]::IsNullOrWhiteSpace($message)) {
                throw "Workspace empty project failure is not a structured CLI fault: code=$code message=$message"
            }
        }
        Start-Sleep -Milliseconds 500
        $emptyImage = "$Prefix.workspace-empty.png"
        [void](FrameColors $empty.Window $emptyImage)
        $palette = Get-CurvePaletteHits $emptyImage
        if ($palette.Total -ne 0) { throw "Workspace empty rendered curve palette pixels ($($palette.Total))" }
        Log -Level PASS -Message "Workspace empty verified: no project, idle metrics, no curve; screenshot $emptyImage"
    } finally {
        Stop-VerifiedUi $empty
    }

    # The packaged replay lasts 1.51 s and daemon subscriptions only deliver new samples.
    # Keep the first Tx as replay origin and shift only the six Rx frames by 9.5 s so UI subscriptions attach before the same three signal groups arrive.
    $mixedReplay = "$Prefix.workspace-mixed.asc"
    $stampCount = 0
    $shiftedReplay = foreach ($line in [IO.File]::ReadAllLines($Replay, [Text.Encoding]::UTF8)) {
        $match = [regex]::Match($line, '^(\s*)([0-9]+\.[0-9]{6})(\s+.*)$')
        if (-not $match.Success) { $line; continue }
        $stampCount++
        if ($stampCount -eq 1) {
            if ($line -notmatch "^\s*0\.000000\s+1\s+Tx\s+111\s") { throw "Unexpected workspace replay origin" }
            $line; continue
        }
        $stamp = ([decimal]::Parse($match.Groups[2].Value, [Globalization.CultureInfo]::InvariantCulture) + [decimal]9.5).ToString('F6', [Globalization.CultureInfo]::InvariantCulture)
        $match.Groups[1].Value + $stamp + $match.Groups[3].Value
    }
    if ($stampCount -ne 7) { throw "Workspace mixed replay expected 7 timestamped frames, got $stampCount in $Replay" }
    [IO.File]::WriteAllLines($mixedReplay, @($shiftedReplay), $script:utf8)

    $mixedArgs = '--replay "{0}" --dbc "{1}" --a2l "{2}" --sample 0x403c:2 --state-dir "{3}"' -f $mixedReplay, $Dbc, $A2l, $mixedState
    $previous = $env:OPENAPE_RECORDINGS
    $env:OPENAPE_RECORDINGS = $mixedState
    try {
        $mixed = Start-VerifiedUi 'Workspace mixed' $UiPath $mixedArgs "$Prefix.workspace-mixed"
    } finally {
        $env:OPENAPE_RECORDINGS = $previous
    }
    try {
        $project = Invoke-OpenApeJson $CliPath $mixed.Port 'project'
        $ids = @(JsonItems (JsonProperty $project 'measurements') | ForEach-Object { [string]$_.id })
        foreach ($expected in @('can:00000100:EngineSpeed', 'xcp:obs_flags')) {
            if ($ids -notcontains $expected) { throw "Workspace mixed project is missing $expected" }
        }
        $deadline = [DateTime]::UtcNow.AddSeconds(15); $frames = 0
        do {
            $metrics = Invoke-OpenApeJson $CliPath $mixed.Port 'metrics'
            $frames = [int64](JsonField $metrics 'daq_frames_total')
            $dropped = [int64](JsonField $metrics 'dropped_frames_total')
            if ($dropped -ne 0) { throw "Workspace mixed replay dropped $dropped DAQ frames" }
            if ($frames -ge 3) { break }
            Assert-VerifiedWindow $mixed.Ui $mixed.Daemon $mixed.Window
            Start-Sleep -Milliseconds 150
        } while ([DateTime]::UtcNow -lt $deadline)
        if ($frames -lt 3) { throw "Workspace mixed replay produced only $frames DAQ frames" }
        Start-Sleep -Milliseconds 300
        $metrics = Invoke-OpenApeJson $CliPath $mixed.Port 'metrics'
        $frames = [int64](JsonField $metrics 'daq_frames_total')
        $dropped = [int64](JsonField $metrics 'dropped_frames_total')
        if ($frames -ne 3 -or $dropped -ne 0) {
            throw "Workspace mixed replay accounting mismatch: DAQ=$frames dropped=$dropped expected 3/0"
        }
        Start-Sleep -Milliseconds 700
        $beforeImage = "$Prefix.workspace-mixed-before.png"
        [void](FrameColors $mixed.Window $beforeImage)
        $beforePalette = Get-CurvePaletteHits $beforeImage
        if ($beforePalette.Total -ne 0) { throw "Workspace mixed had curves before selecting rows ($($beforePalette.Total) palette pixels)" }

        $size = [SmokeWindow]::ClientSize($mixed.Window); if ($size.Length -ne 2) { throw 'Workspace mixed GetClientRect failed' }
        $scale = ([int]$size[0]) / 1320.0
        $x = [int][Math]::Round(160.0 * $scale)
        # CAN 和 DAQ 首帧到达顺序不固定，按可访问名称识别实际行序。
        Assert-VerifiedWindow $mixed.Ui $mixed.Daemon $mixed.Window
        Add-Type -AssemblyName UIAutomationClient
        Add-Type -AssemblyName UIAutomationTypes
        $rows = @{}
        foreach ($id in @('can:00000100:EngineSpeed', 'xcp:obs_flags')) {
            $deadline = [DateTime]::UtcNow.AddSeconds(8)
            do {
                Assert-VerifiedWindow $mixed.Ui $mixed.Daemon $mixed.Window
                $row = Find-UiaElement $mixed.Window $id
                if ($row) { break }
                Start-Sleep -Milliseconds 120
            } while ([DateTime]::UtcNow -lt $deadline)
            if (-not $row) { throw "Mixed replay row missing: $id" }
            $rect = $row.Rect
            $y = [int][Math]::Round($rect.Top + $rect.Height / 2 - [SmokeWindow]::ClientTop($mixed.Window))
            if ($rect.Height -le 0 -or $y -lt 0 -or $y -ge $size[1]) { throw "Mixed replay row outside client: $id" }
            $rows[$id] = $y
        }
        $canY = $rows['can:00000100:EngineSpeed']
        $daqY = $rows['xcp:obs_flags']
        if ($canY -eq $daqY) { throw 'Mixed replay rows overlap' }
        Click-VerifiedWindow $mixed.Ui $mixed.Daemon $mixed.Window $x $canY
        Click-VerifiedWindow $mixed.Ui $mixed.Daemon $mixed.Window $x $daqY
        Start-Sleep -Milliseconds 800
        $mixedImage = "$Prefix.workspace-mixed.png"
        [void](FrameColors $mixed.Window $mixedImage)
        $palette = Get-CurvePaletteHits $mixedImage
        $otherMixed = @(2..7 | Where-Object { $palette.Plotted[$_] })
        if (-not $palette.Plotted[0] -or -not $palette.Plotted[1] -or $otherMixed.Count -ne 0) {
            throw "Workspace mixed expected exactly two plotted curves, columns are $($palette.Columns -join '/') and spans are $($palette.Spans -join '/')"
        }
        Log -Level PASS -Message "Workspace mixed verified: CAN+DAQ replay 3/0, two curves at rows y=$canY/$daqY, columns $($palette.Columns[0])/$($palette.Columns[1]); screenshot $mixedImage"
        Click-VerifiedWindow $mixed.Ui $mixed.Daemon $mixed.Window $x $canY
        Key-EditorWindow $mixed.Ui $mixed.Daemon $mixed.Window 0x75
        $limit = [DateTime]::UtcNow.AddSeconds(8)
        do {
            $files = @(Get-ChildItem -LiteralPath $mixedState -Recurse -Filter window.mf4)
            if ($files.Count -eq 1 -and $files[0].Length -gt 64) { break }
            Start-Sleep -Milliseconds 150
        } while ([DateTime]::UtcNow -lt $limit)
        if ($files.Count -ne 1 -or $files[0].Length -le 64) { throw 'F6 did not save one MF4' }
        Start-Sleep -Milliseconds 800
        $offline = "$Prefix.workspace-offline.png"
        [void](FrameColors $mixed.Window $offline)
        $reopened = Get-CurvePaletteHits $offline
        $otherReopened = @(1..7 | Where-Object { $reopened.Plotted[$_] })
        if (-not $reopened.Plotted[0] -or $otherReopened.Count -ne 0) {
            throw "Expected one reopened plotted curve, columns are $($reopened.Columns -join '/')"
        }
        Key-EditorWindow $mixed.Ui $mixed.Daemon $mixed.Window 0x75
        Start-Sleep -Milliseconds 500
        $live = "$Prefix.workspace-live.png"
        [void](FrameColors $mixed.Window $live)
        $livePalette = Get-CurvePaletteHits $live
        $otherLive = @(1..7 | Where-Object { $livePalette.Plotted[$_] })
        if (-not $livePalette.Plotted[0] -or $otherLive.Count -ne 0) {
            throw "Expected one plotted live curve, columns are $($livePalette.Columns -join '/')"
        }
        if ((Get-FileHash $offline).Hash -eq (Get-FileHash $live).Hash) { throw 'Returning to live view had no effect' }
        Log -Level PASS -Message "MF4 window saved, reopened and returned to live view: $offline"
    } finally {
        Stop-VerifiedUi $mixed
    }

}
function Assert-LayoutWindow($UiRecord, $DaemonRecord, [IntPtr]$Window) {
    if (-not (Alive $UiRecord)) { throw "VerifyEditor UI PID $($UiRecord.Id) failed PID/creation/path verification" }
    if (-not (Alive $DaemonRecord)) { throw "VerifyEditor daemon PID $($DaemonRecord.Id) failed PID/creation/path verification" }
    if (-not [SmokeWindow]::Owned($Window, [int]$UiRecord.Id)) { throw "VerifyEditor window is not owned by verified UI PID $($UiRecord.Id)" }
    if (-not [SmokeWindow]::Responsive($Window)) { throw "VerifyEditor window did not respond for verified UI PID $($UiRecord.Id)" }
}
function Assert-EditorWindow($UiRecord, $DaemonRecord, [IntPtr]$Window) {
    Assert-LayoutWindow $UiRecord $DaemonRecord $Window
    $size = [SmokeWindow]::ClientSize($Window)
    $width = if ($size.Length -eq 2) { [int]$size[0] } else { 0 }
    $height = if ($size.Length -eq 2) { [int]$size[1] } else { 0 }
    if ($width -ne 1650 -or $height -ne 1025) { throw "VerifyEditor requires an isolated 1650x1025 client window, got ${width}x${height}" }
}
function Click-EditorWindow($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$X, [int]$Y) {
    Assert-EditorWindow $UiRecord $DaemonRecord $Window
    if (-not [SmokeWindow]::Click($Window, $X, $Y)) { throw "Local click ($X,$Y) failed for verified UI PID $($UiRecord.Id)" }
    Start-Sleep -Milliseconds 400
}
function Key-EditorWindow($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$Key) {
    Assert-EditorWindow $UiRecord $DaemonRecord $Window
    if (-not [SmokeWindow]::Key($Window, $Key)) { throw "Local key $Key failed for verified UI PID $($UiRecord.Id)" }
    Start-Sleep -Milliseconds 150
}
function Char-EditorWindow($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$Character) {
    Assert-EditorWindow $UiRecord $DaemonRecord $Window
    if (-not [SmokeWindow]::Char($Window, $Character)) { throw "Local character $Character failed for verified UI PID $($UiRecord.Id)" }
    Start-Sleep -Milliseconds 50
}
function Convert-RectToClient([IntPtr]$Window, $Rect) {
    if ($Rect.Width -le 0 -or $Rect.Height -le 0) {
        throw 'Cannot map an empty UIA rectangle'
    }
    [SmokeWindow]::DpiAware()
    $screenX = [int]($Rect.X + $Rect.Width / 2.0)
    $screenY = [int]($Rect.Y + $Rect.Height / 2.0)
    $local = [SmokeWindow]::LocalPoint($Window, $screenX, $screenY)
    if ($local.Length -ne 2) { throw 'ScreenToClient returned an unexpected result' }
    $size = [SmokeWindow]::ClientSize($Window)
    if ($size.Length -ne 2) { throw 'GetClientRect failed while mapping a UIA point' }
    if ($local[0] -lt 0 -or $local[1] -lt 0 -or
        $local[0] -ge [int]$size[0] -or $local[1] -ge [int]$size[1]) {
        throw "UIA point ($screenX,$screenY) maps outside the client area at ($($local[0]),$($local[1]))"
    }
    return [pscustomobject]@{ X = [int]$local[0]; Y = [int]$local[1] }
}

function Get-UiaRoot([IntPtr]$Window) {
    [SmokeWindow]::DpiAware()
    return [System.Windows.Automation.AutomationElement]::FromHandle($Window)
}

function Find-UiaElement([IntPtr]$Window, [string]$Label) {
    [SmokeWindow]::DpiAware()
    $root = Get-UiaRoot $Window
    if ($null -eq $root) { return $null }
    try {
        $condition = New-Object System.Windows.Automation.PropertyCondition -ArgumentList @(
            [System.Windows.Automation.AutomationElement]::NameProperty, $Label)
        $found = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condition)
        foreach ($element in $found) {
            $current = $element.Current
            $rect = $current.BoundingRectangle
            if (-not $current.IsOffscreen -and $rect.Width -gt 0 -and $rect.Height -gt 0) {
                return [pscustomobject]@{ Element = $element; Rect = $rect; Label = $Label }
            }
        }
    } catch {
    }
    return $null
}

function Wait-UiaElement($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Label, [int]$Seconds = 8) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        $hit = Find-UiaElement $Window $Label
        if ($hit) { return $hit }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Missing or hidden UIA element: $Label"
}

function Click-UiaLabel($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Label, [int]$Seconds = 8,
                        [System.Diagnostics.Process]$PendingProcess = $null) {
    if ($null -ne $PendingProcess) {
        if ($Label -cne '紧急停止') { throw 'Unexpected guarded approval target' }
        # 等待连接和待审时都有急停按钮。待审插入新控件后必须重新定位，避免误点暂停。
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $prior = ''
        $stable = 0
        do {
            Assert-EditorWindow $UiRecord $DaemonRecord $Window
            if ($PendingProcess.HasExited -or (Find-UiaElement $Window '恢复审批')) { throw 'Lost pending request or paused before emergency' }
            $rootNow = Get-UiaRoot $Window
            $layout = @()
            $areas = @()
            foreach ($title in @('拒绝','暂停审批','确认本次','紧急停止')) {
                if (!$rootNow) { break }
                $condition = New-Object System.Windows.Automation.PropertyCondition -ArgumentList @(
                    [System.Windows.Automation.AutomationElement]::NameProperty, $title)
                $matchesNow = $rootNow.FindAll([System.Windows.Automation.TreeScope]::Descendants,$condition)
                if ($matchesNow.Count -ne 1) { break }
                $node = $matchesNow[0]
                $current = $node.Current
                $rectNow = $current.BoundingRectangle
                if (!$current.IsEnabled -or $current.IsOffscreen -or $rectNow.Width -le 0 -or $rectNow.Height -le 0) { break }
                $clientNow = Convert-RectToClient $Window $rectNow
                $layout += "$title=$rectNow/$($clientNow.X),$($clientNow.Y)"
                $areas += $rectNow
                if ($title -ceq $Label) { $hit = [pscustomobject]@{ Element=$node; Rect=$rectNow; Label=$title } }
            }
            $signature = $layout -join ' | '
            if ($layout.Count -ne 4) { $stable = 0 }
            elseif ($signature -ceq $prior) { $stable++ }
            else { $stable = 1 }
            $prior = $signature
            Log "Emergency target MCP=$($PendingProcess.Id) stable=$stable $signature"
            if ($stable -ge 3) {
                foreach ($other in $areas[0..2]) {
                    if ($other.IntersectsWith($hit.Rect)) { throw 'Emergency overlaps another control' }
                }
                break
            }
            Start-Sleep -Milliseconds 120
        } while ($clock.Elapsed.TotalSeconds -lt $Seconds)
        if ($stable -lt 3 -or $PendingProcess.HasExited) { throw 'Unstable approval; no click' }
        $finalHit = Find-UiaElement $Window $Label
        if (!$finalHit -or !$finalHit.Element.Current.IsEnabled -or !$finalHit.Rect.Equals($hit.Rect)) { throw 'Emergency moved; no click' }
        $hit = $finalHit
    } else {
        $hit = Wait-UiaElement $UiRecord $DaemonRecord $Window $Label $Seconds
    }
    $point = Convert-RectToClient $Window $hit.Rect
    Click-EditorWindow $UiRecord $DaemonRecord $Window $point.X $point.Y
}

function Find-UiaText([IntPtr]$Window, [string]$Needle) {
    [SmokeWindow]::DpiAware()
    $root = Get-UiaRoot $Window
    if ($null -eq $root) { return $null }
    try {
        $found = $root.FindAll(
            [System.Windows.Automation.TreeScope]::Descendants,
            [System.Windows.Automation.Condition]::TrueCondition)
        foreach ($element in $found) {
            $current = $element.Current
            $rect = $current.BoundingRectangle
            if ($current.IsOffscreen -or $rect.Width -le 0 -or $rect.Height -le 0) { continue }
            $name = [string]$current.Name
            $value = ''
            try {
                $pattern = $element.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
                if ($null -ne $pattern) { $value = [string]$pattern.Current.Value }
            } catch {
            }
            $text = if ($name -and $value -and $name -cne $value) { $name + "`n" + $value } else { $name + $value }
            if ($text.IndexOf($Needle, [StringComparison]::Ordinal) -ge 0) {
                return [pscustomobject]@{
                    Element = $element; Rect = $rect; Label = $name; Value = $value; Text = $text
                    Enabled = [bool]$current.IsEnabled
                }
            }
        }
    } catch {
    }
    return $null
}

function Wait-UiaText($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Needle, [int]$Seconds = 8) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        $hit = Find-UiaText $Window $Needle
        if ($hit) { return $hit }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Missing or hidden UIA text: $Needle"
}

function Get-UiaTextEntries([IntPtr]$Window) {
    [SmokeWindow]::DpiAware()
    $root = Get-UiaRoot $Window
    if ($null -eq $root) { return @() }
    $entries = @()
    try {
        $found = $root.FindAll(
            [System.Windows.Automation.TreeScope]::Descendants,
            [System.Windows.Automation.Condition]::TrueCondition)
        foreach ($element in $found) {
            try {
                $current = $element.Current
                $rect = $current.BoundingRectangle
                if ($current.IsOffscreen -or $rect.Width -le 0 -or $rect.Height -le 0) { continue }
                $name = [string]$current.Name
                $value = ''
                try {
                    $pattern = $element.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
                    if ($null -ne $pattern) { $value = [string]$pattern.Current.Value }
                } catch {
                }
                if (-not [string]::IsNullOrEmpty($name)) {
                    $entries += [pscustomobject]@{
                        Element = $element; Rect = $rect; Text = $name
                        Enabled = [bool]$current.IsEnabled
                    }
                }
                if (-not [string]::IsNullOrEmpty($value) -and $value -cne $name) {
                    $entries += [pscustomobject]@{
                        Element = $element; Rect = $rect; Text = $value
                        Enabled = [bool]$current.IsEnabled
                    }
                }
            } catch {
            }
        }
    } catch {
    }
    return $entries
}

function Find-UiaTextMatch([IntPtr]$Window, [string]$Pattern) {
    foreach ($entry in @(Get-UiaTextEntries $Window)) {
        if ([regex]::IsMatch($entry.Text, $Pattern)) { return $entry }
    }
    return $null
}

function Wait-UiaTextMatch($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Pattern, [string]$Description, [int]$Seconds = 8) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        $hit = Find-UiaTextMatch $Window $Pattern
        if ($null -ne $hit) { return $hit }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Missing or hidden UIA text matching: $Description"
}

function Wait-UiaTextAbsent($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Pattern, [string]$Description, [int]$Seconds = 8) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        if ($null -eq (Find-UiaTextMatch $Window $Pattern)) { return }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Unexpected visible UIA text matching: $Description"
}

function Wait-UiaEnabledState($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Label, [bool]$Enabled, [int]$Seconds = 8) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        $hit = Find-UiaElement $Window $Label
        if ($null -ne $hit -and ([bool]$hit.Element.Current.IsEnabled) -eq $Enabled) { return $hit }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "UIA element $Label did not become enabled=$Enabled"
}

function Wait-UiaEnabled($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Label, [int]$Seconds = 10) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        $hit = Find-UiaElement $Window $Label
        if ($hit -and $hit.Element.Current.IsEnabled) { return $hit }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Missing, hidden, or disabled UIA element: $Label"
}

function Enter-EditorInput($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Label, [string]$Value) {
    $hit = Wait-UiaElement $UiRecord $DaemonRecord $Window $Label
    $point = Convert-RectToClient $Window $hit.Rect
    Click-EditorWindow $UiRecord $DaemonRecord $Window $point.X $point.Y
    foreach ($character in $Value.ToCharArray()) {
        Char-EditorWindow $UiRecord $DaemonRecord $Window ([int]$character)
    }
}

function Drag-UiaLabelTo($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Label, [int]$X, [int]$Y) {
    Assert-EditorWindow $UiRecord $DaemonRecord $Window
    $hit = Wait-UiaElement $UiRecord $DaemonRecord $Window $Label
    $start = Convert-RectToClient $Window $hit.Rect
    if (-not [SmokeWindow]::Drag($Window, $start.X, $start.Y, $X, $Y)) {
        throw "Pointer drag from UIA element $Label to ($X,$Y) failed"
    }
}

function Get-SmokeDisplays {
    [SmokeWindow]::DpiAware()
    $rows = [SmokeWindow]::Displays()
    if ($rows -is [int[]]) { $rows = @(,$rows) }
    $result = @()
    foreach ($row in $rows) {
        if ($row.Length -ne 5) { continue }
        $result += [pscustomobject]@{
            Left = [int]$row[0]; Top = [int]$row[1]; Right = [int]$row[2]; Bottom = [int]$row[3]
            Primary = ([int]$row[4] -ne 0)
        }
    }
    if (-not $result.Count) { throw 'No display area was reported by EnumDisplayMonitors' }
    return $result
}

function Test-SmokePoint($Display, [int]$X, [int]$Y) {
    return $X -ge $Display.Left -and $X -lt $Display.Right -and
        $Y -ge $Display.Top -and $Y -lt $Display.Bottom
}

function Move-NativeCalibrationWindow($UiRecord, [IntPtr]$Window, [int]$X, [int]$Y, $Display) {
    if (-not [SmokeWindow]::Owned($Window, [int]$UiRecord.Id) -or -not [SmokeWindow]::Responsive($Window)) {
        throw 'Independent calibration window is not owned or responsive before moving'
    }
    $bounds = [SmokeWindow]::WindowBounds($Window)
    if ($bounds.Length -ne 4) { throw 'GetWindowRect failed for the independent calibration window' }
    $width = [Math]::Min([int]($bounds[2] - $bounds[0]), [int]($Display.Right - $Display.Left))
    $height = [Math]::Min([int]($bounds[3] - $bounds[1]), [int]($Display.Bottom - $Display.Top))
    $targetX = [Math]::Min([Math]::Max($X, $Display.Left), $Display.Right - $width)
    $targetY = [Math]::Min([Math]::Max($Y, $Display.Top), $Display.Bottom - $height)
    if (-not [SmokeWindow]::MoveWindow($Window, [int]$targetX, [int]$targetY, $width, $height)) {
        throw "MoveWindow failed for independent calibration window at ($targetX,$targetY)"
    }
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    do {
        $actual = [SmokeWindow]::WindowBounds($Window)
        if ($actual.Length -eq 4 -and [Math]::Abs($actual[0] - $targetX) -le 4 -and [Math]::Abs($actual[1] - $targetY) -le 4) {
            Start-Sleep -Milliseconds 350
            return $actual
        }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Independent calibration window did not move to ($targetX,$targetY)"
}

function Wait-NativeLayoutFile([string]$Path, [int]$Seconds = 8) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        if (Test-Path -LiteralPath $Path -PathType Leaf) {
            $contents = [IO.File]::ReadAllText($Path, [Text.Encoding]::UTF8)
            if ($contents -match '(?m)^surface=native\r?$' -and
                $contents -match '(?m)^native\.display=[A-Za-z0-9:_-]+\r?$' -and
                $contents -match '(?m)^native\.x=-?[0-9]+(?:\.[0-9]+)?\r?$' -and
                $contents -match '(?m)^native\.y=-?[0-9]+(?:\.[0-9]+)?\r?$') {
                return $contents
            }
        }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Native calibration layout was not persisted to $Path"
}

function Wait-VerifiedUiExit($Session, [string]$Phase, [int]$Seconds = 10) {
    if (-not $Session.Process.WaitForExit($Seconds * 1000)) {
        throw "$Phase UI PID $($Session.Process.Id) did not exit after its final window closed"
    }
    if ($Session.Process.ExitCode -ne 0) { throw "$Phase UI exited with code $($Session.Process.ExitCode)" }
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    do {
        $children = @(Children $Session.Process.Id $script:daemonPath)
        $alive = @($script:tracked | Where-Object { Alive $_ })
        if (-not $children.Count -and -not $alive.Count) { break }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($children.Count -or $alive.Count) { throw "$Phase left a sidecar after its UI exited" }
    $Session.Process.Dispose(); $script:ui = $null; $script:win = [IntPtr]::Zero
    Log -Level PASS -Message "$Phase exited without residual sidecar"
}

function Write-ArchiveFixtureFile([string]$Root, [string]$RelativePath, [byte[]]$Bytes) {
    $path = Join-Path -Path $Root -ChildPath ($RelativePath.Replace('/', '\'))
    $parent = Split-Path -Parent $path
    if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
        [void](New-Item -ItemType Directory -Path $parent -Force)
    }
    [IO.File]::WriteAllBytes($path, $Bytes)
}

function Write-ArchiveFixtureText([string]$Root, [string]$RelativePath, [string]$Text) {
    Write-ArchiveFixtureFile -Root $Root -RelativePath $RelativePath -Bytes ($script:utf8.GetBytes($Text))
}

function New-ExperimentArchiveFixture([string]$Prefix, [string]$Name) {
    $root = '{0}.{1}.material' -f $Prefix, $Name
    $output = '{0}.{1}.output' -f $Prefix, $Name
    if (Test-Path -LiteralPath $root) { throw "Archive fixture material directory already exists: $root" }
    if (Test-Path -LiteralPath $output) { throw "Archive fixture output directory already exists: $output" }
    [void](New-Item -ItemType Directory -Path $root -Force)
    $nl = [Environment]::NewLine
    $selectionText = (@(
        '{'
        '  "info": {'
        '    "vehicle": "VehicleA",'
        '    "condition": "Idle",'
        '    "batch": "B-01",'
        '    "experiment_id": "exp-001",'
        '    "started_at_unix_ms": 1767225600000,'
        '    "finished_at_unix_ms": 1767225600500,'
        '    "software_version": "0.5.0",'
        '    "versions": {"daemon": "0.5.0"}'
        '  },'
        '  "project": "project.toml",'
        '  "events": "events/events.json",'
        '  "cdfx_before": "cdfx/before.cdfx",'
        '  "cdfx_after": "cdfx/after.cdfx",'
        '  "recordings_dir": "recordings",'
        '  "dependencies_dir": "dependencies",'
        '  "scripts_dir": "scripts",'
        '  "audits_dir": "audit",'
        '  "reports_dir": "report",'
        '  "axis_references": []'
        '}'
    ) -join $nl) + $nl
    $eventsText = (@(
        '['
        '  {"time_us": 0, "kind": "start"},'
        '  {"time_us": 500000, "kind": "stop"}'
        ']'
    ) -join $nl) + $nl
    $projectText = 'schema_version = 1' + $nl + 'a2l = "dependencies/ecu.a2l"' + $nl
    $beforeText = '<?xml version="1.0"?><MSRSW><V>1</V></MSRSW>' + $nl
    $afterText = '<?xml version="1.0"?><MSRSW><V>2</V></MSRSW>' + $nl
    $dependencyText = 'ASAP2' + $nl
    $scriptText = 'print("ok")' + $nl
    $auditText = '{"ok":true}' + $nl
    $reportText = '# Report' + $nl
    $scriptBytes = $script:utf8.GetBytes($scriptText)
    # fixtures/mf4/golden.minimal.mf4: MF4 4.10, channels engine_speed/throttle, five rows.
    $mf4Path = Join-Path $PSScriptRoot '..\fixtures\mf4\golden.minimal.mf4'
    [byte[]]$mf4Bytes = [IO.File]::ReadAllBytes($mf4Path)
    Write-ArchiveFixtureText -Root $root -RelativePath 'project.toml' -Text $projectText
    Write-ArchiveFixtureText -Root $root -RelativePath 'events/events.json' -Text $eventsText
    Write-ArchiveFixtureText -Root $root -RelativePath 'cdfx/before.cdfx' -Text $beforeText
    Write-ArchiveFixtureText -Root $root -RelativePath 'cdfx/after.cdfx' -Text $afterText
    Write-ArchiveFixtureFile -Root $root -RelativePath 'recordings/run.mf4' -Bytes $mf4Bytes
    Write-ArchiveFixtureText -Root $root -RelativePath 'dependencies/ecu.a2l' -Text $dependencyText
    Write-ArchiveFixtureText -Root $root -RelativePath 'scripts/check.lua' -Text $scriptText
    Write-ArchiveFixtureText -Root $root -RelativePath 'audit/write-audit.jsonl' -Text $auditText
    Write-ArchiveFixtureText -Root $root -RelativePath 'report/report.md' -Text $reportText
    Write-ArchiveFixtureText -Root $root -RelativePath 'selection.json' -Text $selectionText
    return [pscustomobject]@{
        Root = $root; Output = $output; Selection = (Join-Path $root 'selection.json')
        Script = (Join-Path $root 'scripts\check.lua'); ScriptBytes = $scriptBytes
        Manifest = (Join-Path $output 'manifest.json'); Checksums = (Join-Path $output 'SHA256SUMS')
    }
}

function Set-ArchivePathInput($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Label, [string]$Value) {
    $hit = Wait-UiaElement $UiRecord $DaemonRecord $Window $Label
    $point = Convert-RectToClient $Window $hit.Rect
    Click-EditorWindow $UiRecord $DaemonRecord $Window $point.X $point.Y
    foreach ($character in $Value.ToCharArray()) {
        if (-not [SmokeWindow]::Owned($Window, [int]$UiRecord.Id) -or
            -not [SmokeWindow]::Char($Window, [int]$character)) { throw 'Archive input lost its verified window' }
        Start-Sleep -Milliseconds 10
    }
    Start-Sleep -Milliseconds 250
}

function Wait-ArchiveApprovalReady($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$Seconds = 12) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        if (Find-UiaElement $Window '已核对结果') {
            Click-UiaLabel $UiRecord $DaemonRecord $Window '已核对结果'
            [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '允许一次请求' 10)
            return
        }
        if (Find-UiaElement $Window '允许一次请求') { return }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw 'Archive collaboration bar did not return to an approvable state'
}

function Wait-ArchiveEnabled($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Label, [bool]$Desired, [int]$Seconds = 20) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        $hit = Find-UiaElement $Window $Label
        if ($null -ne $hit -and ([bool]$hit.Element.Current.IsEnabled) -eq $Desired) { return $hit }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Archive UIA element $Label enabled state did not become $Desired"
}

function Find-ArchiveUiaText([IntPtr]$Window, [string[]]$Needles) {
    $root = Get-UiaRoot $Window
    if ($null -eq $root) { return $null }
    try {
        $elements = $root.FindAll(
            [System.Windows.Automation.TreeScope]::Descendants,
            [System.Windows.Automation.Condition]::TrueCondition)
    } catch {
        return $null
    }
    foreach ($element in $elements) {
        try {
            $current = $element.Current
            if ($current.IsOffscreen) { continue }
            $texts = @([string]$current.Name)
            try {
                $pattern = $element.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
                if ($null -ne $pattern) { $texts += [string]$pattern.Current.Value }
            } catch {
            }
            foreach ($text in $texts) {
                if ([string]::IsNullOrEmpty($text)) { continue }
                foreach ($needle in $Needles) {
                    if ($text.IndexOf($needle, [StringComparison]::Ordinal) -ge 0) {
                        return [pscustomobject]@{ Element = $element; Text = $text; Needle = $needle }
                    }
                }
            }
        } catch {
        }
    }
    return $null
}

function Wait-ArchiveUiaText($UiRecord, $DaemonRecord, [IntPtr]$Window, [string[]]$Needles, [int]$Seconds = 20) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        $hit = Find-ArchiveUiaText $Window $Needles
        if ($null -ne $hit) { return $hit }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Missing archive UI text: $($Needles -join ' | ')"
}

function Open-ArchiveDialog($UiRecord, $DaemonRecord, [IntPtr]$Window) {
    Click-UiaLabel $UiRecord $DaemonRecord $Window '实验归档'
    foreach ($label in @('实验材料根目录', '归档输出目录')) {
        [void](Wait-UiaElement $UiRecord $DaemonRecord $Window $label)
    }
}

function Close-ArchiveDialog($UiRecord, $DaemonRecord, [IntPtr]$Window) {
    Key-EditorWindow $UiRecord $DaemonRecord $Window 27
    $deadline = [DateTime]::UtcNow.AddSeconds(8)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        if (-not (Find-UiaElement $Window '实验材料根目录')) { return }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw 'Archive dialog did not close'
}

function Assert-ArchiveNoLocalPaths([string]$Text, [string[]]$Values, [string]$Label) {
    if ($Text -match '(?i)(^|[^A-Za-z0-9_])[A-Za-z]:[\\/]{1,2}') {
        throw "$Label leaked an absolute drive path"
    }
    foreach ($value in $Values) {
        if ([string]::IsNullOrEmpty($value)) { continue }
        foreach ($candidate in @($value, $value.Replace('\', '\\'), $value.Replace('\', '/'))) {
            if (-not [string]::IsNullOrEmpty($candidate) -and
                $Text.IndexOf($candidate, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                throw "$Label leaked a local path or sensitive fixture value"
            }
        }
    }
}

function Assert-ArchiveRelativePath([string]$PathValue, [string]$Label) {
    if ([string]::IsNullOrWhiteSpace($PathValue) -or $PathValue.StartsWith('/') -or
        $PathValue.StartsWith('\') -or $PathValue.Contains('\') -or $PathValue.Contains(':')) {
        throw "$Label is not a safe relative path"
    }
    foreach ($part in @($PathValue -split '/')) {
        if ($part -eq '' -or $part -eq '.' -or $part -eq '..') {
            throw "$Label contains an unsafe path segment"
        }
    }
}

function Assert-ArchiveOutput([string]$OutputDirectory, [string]$SourceRoot, [string]$Prefix) {
    $payloads = @(
        'project.toml', 'events/events.json', 'cdfx/before.cdfx', 'cdfx/after.cdfx',
        'cdfx/diff.json', 'recordings/run.mf4', 'dependencies/ecu.a2l', 'scripts/check.lua',
        'audit/write-audit.jsonl', 'report/report.md')
    foreach ($relative in @('manifest.json', 'SHA256SUMS') + $payloads) {
        $path = Join-Path -Path $OutputDirectory -ChildPath ($relative.Replace('/', '\'))
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Archive output is missing $relative" }
    }
    $files = @(Get-ChildItem -LiteralPath $OutputDirectory -Recurse -File)
    if ($files.Count -ne 12) { throw "Archive output contains $($files.Count) files, expected 12" }
    $manifestPath = Join-Path $OutputDirectory 'manifest.json'
    $checksumPath = Join-Path $OutputDirectory 'SHA256SUMS'
    $manifestText = [IO.File]::ReadAllText($manifestPath, $script:utf8)
    $checksumText = [IO.File]::ReadAllText($checksumPath, $script:utf8)
    Assert-ArchiveNoLocalPaths $manifestText @($SourceRoot, $OutputDirectory, $Prefix) 'archive manifest'
    Assert-ArchiveNoLocalPaths $checksumText @($SourceRoot, $OutputDirectory, $Prefix) 'archive checksums'
    $manifest = $manifestText | ConvertFrom-Json -ErrorAction Stop
    if ([int64](JsonProperty $manifest 'schema_version') -ne 2 -or
        (JsonField $manifest 'kind') -cne 'reproducible_experiment' -or
        [bool](JsonProperty $manifest 'redacted') -ne $false -or
        [int64](JsonProperty $manifest 'event_count') -ne 2) {
        throw 'Archive manifest category or counts do not match the strict fixture'
    }
    $info = JsonProperty $manifest 'info'
    if ((JsonField $info 'vehicle') -cne 'VehicleA' -or (JsonField $info 'condition') -cne 'Idle' -or
        (JsonField $info 'batch') -cne 'B-01' -or (JsonField $info 'experiment_id') -cne 'exp-001' -or
        (JsonField $info 'started_at_unix_ms') -cne '1767225600000' -or
        (JsonField $info 'finished_at_unix_ms') -cne '1767225600500') {
        throw 'Archive manifest did not retain the previewed experiment identity and window'
    }
    $versions = JsonProperty $info 'versions'
    if ((JsonField $versions 'daemon') -cne '0.5.0') { throw 'Archive manifest version map is missing daemon version' }
    $axisReferences = @(JsonProperty $manifest 'axis_references')
    if ($axisReferences.Count -ne 0) { throw 'Archive manifest unexpectedly contained axis references' }
    $recordings = @(JsonProperty $manifest 'recordings')
    if ($recordings.Count -ne 1) { throw 'Archive manifest expected one MF4 recording' }
    $recording = $recordings[0]
    $channels = @(JsonProperty $recording 'channels')
    if ((JsonField $recording 'path') -cne 'recordings/run.mf4' -or
        [int64](JsonProperty $recording 'rows') -ne 5 -or
        [int64](JsonProperty $recording 'first_time_us') -ne 0 -or
        [int64](JsonProperty $recording 'last_time_us') -ne 400000 -or
        $channels.Count -ne 2 -or [string]$channels[0] -cne 'engine_speed' -or
        [string]$channels[1] -cne 'throttle') {
        throw 'Archive manifest MF4 summary does not match golden.minimal.mf4'
    }
    $entries = @(JsonProperty $manifest 'entries')
    if ($entries.Count -ne $payloads.Count) {
        throw "Archive manifest has $($entries.Count) payload entries, expected $($payloads.Count)"
    }
    $entryPaths = @{}
    foreach ($entry in $entries) {
        $path = [string](JsonField $entry 'path')
        Assert-ArchiveRelativePath $path 'manifest entry path'
        $entryPaths[$path] = (JsonField $entry 'sha256')
    }
    foreach ($relative in $payloads) {
        if (-not $entryPaths.ContainsKey($relative)) { throw "Archive manifest is missing $relative" }
    }
    $checksumLines = @($checksumText -split '\r?\n' | Where-Object { $_ -ne '' })
    if ($checksumLines.Count -ne ($payloads.Count + 1)) {
        throw "SHA256SUMS has $($checksumLines.Count) entries, expected $($payloads.Count + 1)"
    }
    $entryPaths['manifest.json'] = (Get-FileHash -LiteralPath $manifestPath -Algorithm SHA256).Hash
    foreach ($line in $checksumLines) {
        if ($line -cnotmatch '^([0-9a-f]{64})  (.+)$') { throw 'SHA256SUMS contains an invalid line' }
        $digest = $Matches[1]; $relative = $Matches[2]
        Assert-ArchiveRelativePath $relative 'checksum path'
        if ($entryPaths[$relative] -ne $digest) { throw "Unexpected or conflicting archive digest for $relative" }
        $target = Join-Path $OutputDirectory $relative
        if ((Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash -ne $digest) {
            throw "Archive bytes differ from checksum for $relative"
        }
        $entryPaths.Remove($relative)
    }
    if ($entryPaths.Count -ne 0) { throw 'Archive checksums are incomplete' }
    $sourceMf4 = Join-Path -Path $SourceRoot -ChildPath 'recordings\run.mf4'
    $outputMf4 = Join-Path -Path $OutputDirectory -ChildPath 'recordings\run.mf4'
    if ((Get-FileHash -LiteralPath $sourceMf4 -Algorithm SHA256).Hash -ne
        (Get-FileHash -LiteralPath $outputMf4 -Algorithm SHA256).Hash) {
        throw 'Archive MF4 bytes changed from the golden fixture'
    }
}

function Start-ArchiveMcpApproval($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$CliPath, [string]$Prefix, [string]$Name, [string]$ToolName, [hashtable]$Arguments = @{}) {
    $inputPath = "$Prefix.mcp.$Name.in"
    $outputPath = "$Prefix.mcp.$Name.out"
    $params = @{ name = $ToolName; arguments = $Arguments }
    $request = @{ jsonrpc = '2.0'; id = 1; method = 'tools/call'; params = $params } |
        ConvertTo-Json -Depth 8 -Compress
    Click-UiaLabel $UiRecord $DaemonRecord $Window '允许一次请求'
    Start-Sleep -Milliseconds 250
    [IO.File]::WriteAllText($inputPath, $request + [Environment]::NewLine, $script:utf8)
    $process = Start-Process -FilePath $CliPath -ArgumentList 'mcp' -WorkingDirectory (Split-Path -Parent $CliPath) `
        -RedirectStandardInput $inputPath -RedirectStandardOutput $outputPath -PassThru
    try {
        $deadline = [DateTime]::UtcNow.AddSeconds(12)
        do {
            Assert-EditorWindow $UiRecord $DaemonRecord $Window
            if (Find-UiaElement $Window '确认本次') {
                return [pscustomobject]@{ Process = $process; InputPath = $inputPath; OutputPath = $outputPath; Tool = $ToolName }
            }
            $process.Refresh()
            if ($process.HasExited) {
                $detail = if (Test-Path -LiteralPath $outputPath) { [IO.File]::ReadAllText($outputPath, $script:utf8) } else { '' }
                throw "MCP $ToolName exited before approval: $detail"
            }
            Start-Sleep -Milliseconds 120
        } while ([DateTime]::UtcNow -lt $deadline)
        throw "MCP $ToolName did not reach approval"
    } catch {
        try {
            if (-not $process.HasExited) { $process.Kill(); [void]$process.WaitForExit(3000) }
        } catch {
        }
        $process.Dispose()
        throw
    }
}

function Complete-ArchiveMcpApproval($UiRecord, $DaemonRecord, [IntPtr]$Window, $Approval) {
    Click-UiaLabel $UiRecord $DaemonRecord $Window '确认本次'
    if (-not $Approval.Process.WaitForExit(20000)) {
        throw "MCP $($Approval.Tool) did not exit after desktop approval"
    }
    $raw = [IO.File]::ReadAllText($Approval.OutputPath, $script:utf8)
    if ([string]::IsNullOrWhiteSpace($raw)) { throw "MCP $($Approval.Tool) returned no output" }
    try {
        $row = $raw | ConvertFrom-Json -ErrorAction Stop
    } catch {
        throw "MCP $($Approval.Tool) returned invalid JSON: $raw"
    }
    if ((JsonField $row 'id') -ne '1') { throw "MCP $($Approval.Tool) response id did not match" }
    $result = JsonProperty $row 'result'
    if ($null -eq $result) { throw "MCP $($Approval.Tool) returned no result: $raw" }
    $content = @(JsonProperty $result 'content')
    if ($content.Count -lt 1) { throw "MCP $($Approval.Tool) result had no content" }
    return [pscustomobject]@{
        IsError = [bool](JsonProperty $result 'isError')
        Text = [string](JsonField $content[0] 'text')
        Raw = $raw
    }
}

function Stop-ArchiveMcpAttempt($Approval) {
    try {
        $Approval.Process.Refresh()
        if (-not $Approval.Process.HasExited) {
            $Approval.Process.Kill()
            [void]$Approval.Process.WaitForExit(3000)
        }
    } catch {
    } finally {
        $Approval.Process.Dispose()
    }
}

function Verify-ExperimentArchive([string]$UiPath, [string]$CliPath, [string]$Prefix) {
    $manualState = "$Prefix.archive-manual-state"
    if (Test-Path -LiteralPath $manualState) { throw "Archive manual state already exists: $manualState" }
    [void](New-Item -ItemType Directory -Path $manualState)
    $manual = New-ExperimentArchiveFixture $Prefix 'manual'
    $manualUi = Start-VerifiedUi 'Archive manual' $UiPath ('--demo --state-dir "{0}"' -f $manualState) "$Prefix.archive-manual"
    try {
        Open-ArchiveDialog $manualUi.Ui $manualUi.Daemon $manualUi.Window
        Set-ArchivePathInput $manualUi.Ui $manualUi.Daemon $manualUi.Window '实验材料根目录' $manual.Root
        Set-ArchivePathInput $manualUi.Ui $manualUi.Daemon $manualUi.Window '归档输出目录' $manual.Output
        [void](Wait-ArchiveEnabled $manualUi.Ui $manualUi.Daemon $manualUi.Window '读取并预览' $true)
        Click-UiaLabel $manualUi.Ui $manualUi.Daemon $manualUi.Window '读取并预览'
        [void](Wait-ArchiveEnabled $manualUi.Ui $manualUi.Daemon $manualUi.Window '批准并发布' $true 30)
        Click-UiaLabel $manualUi.Ui $manualUi.Daemon $manualUi.Window '批准并发布'
        [void](Wait-ArchiveUiaText $manualUi.Ui $manualUi.Daemon $manualUi.Window @('发布成功并通过独立复核') 30)
        Assert-ArchiveOutput $manual.Output $manual.Root $Prefix
        [void](Wait-ArchiveEnabled $manualUi.Ui $manualUi.Daemon $manualUi.Window '批准并发布' $false)
        Close-ArchiveDialog $manualUi.Ui $manualUi.Daemon $manualUi.Window
    } finally {
        Stop-VerifiedUi $manualUi
    }
    Log -Level PASS -Message 'Archive manual preview and publish produced strict verifiable output'

    $reopenUi = Start-VerifiedUi 'Archive reopen' $UiPath ('--demo --state-dir "{0}"' -f $manualState) "$Prefix.archive-reopen"
    try {
        Open-ArchiveDialog $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window
        Set-ArchivePathInput $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window '实验材料根目录' $manual.Root
        Set-ArchivePathInput $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window '归档输出目录' $manual.Output
        [void](Wait-ArchiveEnabled $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window '复核输出' $true)
        Click-UiaLabel $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window '复核输出'
        [void](Wait-ArchiveUiaText $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window @('独立复核通过') 30)
        Assert-ArchiveOutput $manual.Output $manual.Root $Prefix
        $manifestBefore = (Get-FileHash -LiteralPath $manual.Manifest -Algorithm SHA256).Hash
        $checksumsBefore = (Get-FileHash -LiteralPath $manual.Checksums -Algorithm SHA256).Hash
        $selectionText = [IO.File]::ReadAllText($manual.Selection, $script:utf8)
        $projectLine = '  "project": "project.toml",'
        if ($selectionText.IndexOf($projectLine, [StringComparison]::Ordinal) -lt 0) {
            throw 'Archive fixture selection.json is missing the expected project field'
        }
        $selectionText = $selectionText.Replace($projectLine, '  "project": "../escape.toml",')
        [IO.File]::WriteAllText($manual.Selection, $selectionText, $script:utf8)
        [void](Wait-ArchiveEnabled $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window '读取并预览' $true)
        Click-UiaLabel $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window '读取并预览'
        [void](Wait-ArchiveUiaText $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window @('非法相对路径') 20)
        [void](Wait-ArchiveEnabled $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window '读取并预览' $true)
        $publishButton = Wait-UiaElement $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window '批准并发布'
        if ([bool]$publishButton.Element.Current.IsEnabled) { throw 'Path traversal selection remained publishable' }
        if ((Get-FileHash -LiteralPath $manual.Manifest -Algorithm SHA256).Hash -ne $manifestBefore -or
            (Get-FileHash -LiteralPath $manual.Checksums -Algorithm SHA256).Hash -ne $checksumsBefore) {
            throw 'Rejected path traversal changed the existing archive'
        }
        Close-ArchiveDialog $reopenUi.Ui $reopenUi.Daemon $reopenUi.Window
    } finally {
        Stop-VerifiedUi $reopenUi
    }
    Log -Level PASS -Message 'Archive reopened across processes and rejected traversal without rewriting output'

    $mcpState = "$Prefix.archive-mcp-state"
    if (Test-Path -LiteralPath $mcpState) { throw "Archive MCP state already exists: $mcpState" }
    [void](New-Item -ItemType Directory -Path $mcpState)
    $mcpFixture = New-ExperimentArchiveFixture $Prefix 'mcp'
    $mcpUi = Start-VerifiedUi 'Archive MCP' $UiPath ('--demo --state-dir "{0}"' -f $mcpState) "$Prefix.archive-mcp"
    try {
        Open-ArchiveDialog $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window
        Set-ArchivePathInput $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '实验材料根目录' $mcpFixture.Root
        Set-ArchivePathInput $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '归档输出目录' $mcpFixture.Output
        [void](Wait-ArchiveEnabled $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '读取并预览' $true)
        Click-UiaLabel $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '读取并预览'
        [void](Wait-ArchiveEnabled $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '批准并发布' $true 30)
        Close-ArchiveDialog $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window
        [void](Wait-UiaElement $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '允许一次请求')

        $approval = Start-ArchiveMcpApproval $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window $CliPath $Prefix 'experiment-stale' 'experiment_publish' @{}
        try {
            [IO.File]::AppendAllText($mcpFixture.Script, '-- material changed before approval' + [Environment]::NewLine, $script:utf8)
            $failed = Complete-ArchiveMcpApproval $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window $approval
        } finally {
            Stop-ArchiveMcpAttempt $approval
        }
        if (-not $failed.IsError -or $failed.Text -cnotmatch '^MCP_UNKNOWN:') {
            throw "Stale experiment_publish approval was not rejected as MCP_UNKNOWN: $($failed.Text)"
        }
        Assert-ArchiveNoLocalPaths $failed.Raw @($mcpFixture.Root, $mcpFixture.Output, $Prefix, 'selection.json', 'check.lua', 'run.mf4') 'failed experiment_publish receipt'
        if (Test-Path -LiteralPath $mcpFixture.Output) { throw 'Stale approval created an archive output directory' }
        Wait-ArchiveApprovalReady $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window
        Log -Level PASS -Message 'experiment_publish failed closed when material changed after preview'

        [IO.File]::WriteAllBytes($mcpFixture.Script, [byte[]]$mcpFixture.ScriptBytes)
        Open-ArchiveDialog $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window
        [void](Wait-ArchiveEnabled $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '读取并预览' $true)
        Click-UiaLabel $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '读取并预览'
        [void](Wait-ArchiveEnabled $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '批准并发布' $true 30)
        Close-ArchiveDialog $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window
        [void](Wait-UiaElement $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '允许一次请求')

        $approval = Start-ArchiveMcpApproval $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window $CliPath $Prefix 'experiment-success' 'experiment_publish' @{}
        try {
            $succeeded = Complete-ArchiveMcpApproval $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window $approval
        } finally {
            Stop-ArchiveMcpAttempt $approval
        }
        if ($succeeded.IsError -or $succeeded.Text -cnotmatch '^试验归档已发布并复核 · SHA-256 [0-9a-f]{64}$') {
            throw "Unexpected experiment_publish success receipt: $($succeeded.Text)"
        }
        Assert-ArchiveNoLocalPaths $succeeded.Raw @($mcpFixture.Root, $mcpFixture.Output, $Prefix, 'selection.json', 'check.lua', 'run.mf4') 'experiment_publish success receipt'
        Assert-ArchiveOutput $mcpFixture.Output $mcpFixture.Root $Prefix
        Open-ArchiveDialog $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window
        [void](Wait-ArchiveEnabled $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '复核输出' $true)
        Click-UiaLabel $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '复核输出'
        [void](Wait-ArchiveUiaText $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window @('独立复核通过') 30)
        Assert-ArchiveOutput $mcpFixture.Output $mcpFixture.Root $Prefix
        Close-ArchiveDialog $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window
        [void](Wait-UiaElement $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window '允许一次请求')

        $approval = Start-ArchiveMcpApproval $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window $CliPath $Prefix 'history' 'operation_history' @{}
        try {
            $historyResponse = Complete-ArchiveMcpApproval $mcpUi.Ui $mcpUi.Daemon $mcpUi.Window $approval
        } finally {
            Stop-ArchiveMcpAttempt $approval
        }
        if ($historyResponse.IsError) { throw "operation_history failed: $($historyResponse.Text)" }
        $history = $historyResponse.Text | ConvertFrom-Json -ErrorAction Stop
        $events = @(JsonProperty $history 'events')
        $lastSeq = [int64](JsonProperty $history 'last_seq')
        if ($events.Count -lt 2 -or [int64](JsonProperty $events[$events.Count - 1] 'seq') -ne $lastSeq) {
            throw 'Archive operation history snapshot was incomplete'
        }
        for ($index = 1; $index -lt $events.Count; $index++) {
            if ([int64](JsonProperty $events[$index] 'seq') -ne ([int64](JsonProperty $events[$index - 1] 'seq') + 1)) {
                throw 'Archive operation history sequence contained a gap'
            }
        }
        Assert-ArchiveNoLocalPaths $historyResponse.Raw @(
            $mcpFixture.Root, $mcpFixture.Output, $Prefix, 'VehicleA', 'exp-001', 'B-01',
            'selection.json', 'check.lua', 'run.mf4') 'archive operation history'
    } finally {
        Stop-VerifiedUi $mcpUi
    }
    Log -Level PASS -Message 'experiment_publish approved once, re-verified, and kept receipts/history path-free'
}
function Save-LayoutEvidence($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Base, [string[]]$Labels) {
    Assert-LayoutWindow $UiRecord $DaemonRecord $Window
    [SmokeWindow]::DpiAware()
    $frame = FrameColors $Window "$Base.png"
    if ($frame.Colors -lt 6) { throw "Blank layout frame $Base" }
    $rects = @()
    foreach ($label in $Labels) {
        $hit = Find-UiaElement $Window $label
        if (-not $hit) { throw "Missing layout control $label" }
        $r = $hit.Rect
        $a = [SmokeWindow]::LocalPoint($Window, [Math]::Floor($r.Left), [Math]::Floor($r.Top))
        $b = [SmokeWindow]::LocalPoint($Window, [Math]::Ceiling($r.Right), [Math]::Ceiling($r.Bottom))
        if ($a.Length -ne 2 -or $b.Length -ne 2) { throw "Cannot map $label" }
        $rects += ,@($a[0],$a[1],$b[0],$b[1])
    }
    $record = @{width=$frame.Width; height=$frame.Height; dpi=[SmokeWindow]::GetDpiForWindow($Window)
                labels=$Labels; rects=$rects}
    $record | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath "$Base.json" -Encoding UTF8
    $guard = Join-Path $PSScriptRoot 'p10_guard.py'
    $python = Get-Command python.exe -ErrorAction SilentlyContinue
    if ($python -and $python.Source -notlike '*\Microsoft\WindowsApps\*') {
        & $python.Source -B $guard --layout "$Base.json"
    } elseif (Get-Command uv.exe -ErrorAction SilentlyContinue) {
        uv.exe run --offline --no-project python -B $guard --layout "$Base.json"
    } else {
        py.exe -3 -B $guard --layout "$Base.json"
    }
    if ($LASTEXITCODE -ne 0) { throw "Layout check failed at $Base" }
}

function Test-EditorLayout($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$Prefix) {
    $labels = @('连接与配置','录制窗口  F6','任务历史')
    Save-LayoutEvidence $UiRecord $DaemonRecord $Window "$Prefix.layout" $labels
    $bounds = [SmokeWindow]::WindowBounds($Window)
    $initial = [SmokeWindow]::ClientSize($Window)
    if ($bounds.Length -ne 4 -or $initial.Length -ne 2) { throw 'Cannot snapshot editor bounds' }
    $w = $bounds[2] - $bounds[0]
    $h = $bounds[3] - $bounds[1]
    try {
        if (-not [SmokeWindow]::MoveWindow($Window,$bounds[0],$bounds[1],($w-120),($h-80))) { throw 'Cannot resize editor' }
        Start-Sleep -Milliseconds 600
        $small = [SmokeWindow]::ClientSize($Window)
        if ($small.Length -ne 2 -or $small[0] -ge $initial[0] -or $small[1] -ge $initial[1]) { throw 'No smaller viewport' }
        Save-LayoutEvidence $UiRecord $DaemonRecord $Window "$Prefix.layout-small" $labels
    } finally {
        Assert-LayoutWindow $UiRecord $DaemonRecord $Window
        if (-not [SmokeWindow]::MoveWindow($Window,$bounds[0],$bounds[1],$w,$h)) { throw 'Cannot restore editor' }
        Start-Sleep -Milliseconds 600
        $restored = [SmokeWindow]::ClientSize($Window)
        if (($restored -join ',') -ne ($initial -join ',')) { throw 'Editor client size changed' }
    }
}

# P10.18: use the daemon task timeline, independent of the collaboration feed.
function Test-FailedTaskStep($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$CliPath, [int]$Port, [string]$Prefix) {
    $before = Invoke-OpenApeJson $CliPath $Port 'task-history'
    $watermark = if ($before.events.Count) { [int64]$before.events[0].seq } else { 0 }

    # The demo ECU has 64 KiB. Follow the out-of-range read with a successful
    # read so a stale or unfiltered panel cannot satisfy the lookup.
    $rejected = Invoke-OpenApeCommand $CliPath $Port 'read --channel demo --address 0x10000 --len 1'
    if ($rejected.ExitCode -eq 0) { throw 'Demo ECU accepted an out-of-range read' }
    $fault = Convert-OpenApeJson $rejected.Stderr 'out-of-range read'
    if (-not $fault.code) { throw 'Missing read diagnostic' }
    [void](Invoke-OpenApeJson $CliPath $Port 'read --channel demo --address 0x2060 --len 4')

    $page = Invoke-OpenApeJson $CliPath $Port 'task-history'
    $reads = @($page.events | Where-Object {
        $_.seq -gt $watermark -and $_.method -ceq 'Session/ReadMemory' -and
        $_.source -ceq 'cli' -and $_.phase -cin @('done', 'failed')
    })
    if ($page.history_loss -or $reads.Count -ne 2 -or $reads[0].phase -cne 'done' -or
        $reads[1].phase -cne 'failed' -or $reads[0].task -eq $reads[1].task) {
        throw "Expected a failed read followed by a successful read after task sequence $watermark"
    }
    $failed = $reads[1]
    if ($failed.incomplete -or $failed.task -cnotmatch '^[a-fA-F0-9]{32}$' -or
        $failed.step -lt 2 -or $failed.diagnostic -cne [string]$fault.code) {
        throw "Incomplete or mismatched read failure at sequence $($failed.seq)"
    }

    # Match one accessible task-step label, including its second line. Separate
    # searches for the step and diagnostic could match different tasks.
    $title = "$($failed.task) · #$($failed.seq) · 步骤 $($failed.step) · failed · 累计 $($failed.elapsed_us) µs · $($failed.method) · $($failed.source)"
    $detail = "$($failed.unix_ms) ms (Unix) · $($failed.summary)"
    $failureRow = '^' + [regex]::Escape($title) + '(?: · 本步 [0-9]+ µs)?\r?\n' +
        [regex]::Escape($detail) + '[^\r\n]* · 诊断 ' + [regex]::Escape($failed.diagnostic) + '$'
    $successRow = '^' + [regex]::Escape("$($reads[0].task) · #$($reads[0].seq) · 步骤 $($reads[0].step) · done ·")

    Click-UiaLabel $UiRecord $DaemonRecord $Window '任务历史'
    try {
        [void](Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $successRow 'latest successful read')
        Enter-EditorInput $UiRecord $DaemonRecord $Window '按任务号筛选' $failed.task
        Click-UiaLabel $UiRecord $DaemonRecord $Window '查询最新'
        $hit = Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $failureRow $title
        # A transiently empty UIA tree is not evidence that filtering worked.
        $visible = @(Get-UiaTextEntries $Window | ForEach-Object { $_.Text })
        if (-not ($visible -cmatch $failureRow) -or ($visible -cmatch $successRow)) {
            throw "Task filter did not isolate $title"
        }
        [void](FrameColors $Window "$Prefix.task-failed.png")
        [IO.File]::WriteAllText("$Prefix.task-failed.txt", $hit.Text)
        Click-UiaLabel $UiRecord $DaemonRecord $Window '全部任务'
        [void](Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $successRow 'successful read after clearing filter')
    } finally {
        Click-UiaLabel $UiRecord $DaemonRecord $Window '收起任务'
    }
    Wait-UiaTextAbsent $UiRecord $DaemonRecord $Window $successRow 'task timeline after closing'
    Log -Level PASS -Message "Task history located $title · 诊断 $($failed.diagnostic)"
}

function Verify-Editor($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$StateDir, [string]$Prefix) {
    Assert-EditorWindow $UiRecord $DaemonRecord $Window
    Start-Sleep -Seconds 2
    $editorPath = "$Prefix.editor.png"; $readPath = "$Prefix.editor-read.png"
    $confirmPath = "$Prefix.editor-confirm.png"; $resultPath = "$Prefix.editor-result.png"
    $auditPath = Join-Path $StateDir 'write-audit.jsonl'
    Add-Type -AssemblyName UIAutomationClient
    Add-Type -AssemblyName UIAutomationTypes
    Assert-EditorWindow $UiRecord $DaemonRecord $Window
    Test-EditorLayout $UiRecord $DaemonRecord $Window $Prefix
    Test-FailedTaskStep $UiRecord $DaemonRecord $Window $cliPath $restarted.Port $Prefix
    $beforeConfig = Invoke-OpenApeJson $cliPath $restarted.Port 'metrics'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '连接与配置'
    [void](FrameColors $Window "$Prefix.config-before.png")
    Click-UiaLabel $UiRecord $DaemonRecord $Window '完整连接配置草稿'
    foreach ($character in 'schema_version = ?'.ToCharArray()) { Char-EditorWindow $UiRecord $DaemonRecord $Window ([int]$character) }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '应用配置'
    [void](FrameColors $Window "$Prefix.config-invalid.png")
    Click-UiaLabel $UiRecord $DaemonRecord $Window '定位错误行'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '取消'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '连接与配置'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '完整连接配置草稿')
    if (Find-UiaElement $Window '定位错误行') { throw 'Cancelled settings error still visible' }
    $apply = Wait-UiaElement $UiRecord $DaemonRecord $Window '应用配置'
    if ($apply.Element.Current.IsEnabled) { throw 'Cancelled configuration was retained' }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '取消'
    $afterConfig = Invoke-OpenApeJson $cliPath $restarted.Port 'metrics'
    if ([int64](JsonField $afterConfig 'daq_frames_total') -le [int64](JsonField $beforeConfig 'daq_frames_total')) { throw 'Acquisition stalled while rejecting configuration' }
    Log -Level PASS -Message 'Invalid configuration located and cancelled while receiving DAQ'
    Key-EditorWindow $UiRecord $DaemonRecord $Window 113
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '工况页名称')
    foreach ($character in 'Drive'.ToCharArray()) { Char-EditorWindow $UiRecord $DaemonRecord $Window ([int]$character) }
    Key-EditorWindow $UiRecord $DaemonRecord $Window 13
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window 'Drive   1/1')
    [void](FrameColors $Window "$Prefix.page-rename.png")
    foreach ($step in @(
        @{ Click = '标定页'; Expect = '申请写权'; Name = 'calibration' },
        @{ Click = '混合页'; Expect = '分组与共轴'; Name = 'mixed' },
        @{ Click = '观测'; Expect = '隐藏图表'; Name = 'observation' },
        @{ Click = '隐藏图表'; Expect = '显示图表'; Name = 'list' },
        @{ Click = '显示图表'; Expect = '隐藏图表'; Name = 'chart' },
        @{ Click = '仅图表'; Expect = '恢复列表'; Name = 'chart-only' },
        @{ Click = '恢复列表'; Expect = '分组与共轴'; Name = 'combined' },
        @{ Click = '分组与共轴'; Expect = '新建组'; Name = 'groups' }
    )) {
        Click-UiaLabel $UiRecord $DaemonRecord $Window $step.Click
        [void](Wait-UiaElement $UiRecord $DaemonRecord $Window $step.Expect)
        [void](FrameColors $Window "$Prefix.$($step.Name).png")
        if ($step.Name -eq 'chart-only' -and (Find-UiaElement $Window '分组与共轴')) {
            throw 'Chart-only view did not release the selection panel'
        }
        if ($step.Name -eq 'calibration') {
            [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '筛选标定量')
            Key-EditorWindow $UiRecord $DaemonRecord $Window 115
            [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '标定 · 物理值')
            Key-EditorWindow $UiRecord $DaemonRecord $Window 27
            $closeDeadline = [DateTime]::UtcNow.AddSeconds(8)
            while (Find-UiaElement $Window '标定 · 物理值') {
                if ([DateTime]::UtcNow -gt $closeDeadline) { throw 'F4 calibration dialog remained open' }
                Start-Sleep -Milliseconds 120
            }
            Start-Sleep -Milliseconds 300
            [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '筛选标定量')
        }
    }
    Key-EditorWindow $UiRecord $DaemonRecord $Window 27
    # P10.08: real group operations, sort/collapse and recording while chart is hidden.
    Click-UiaLabel $UiRecord $DaemonRecord $Window 'xcp:obs_flags'
    Click-UiaLabel $UiRecord $DaemonRecord $Window 'xcp:obs_rpm'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '隐藏图表'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '显示图表')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '图表已隐藏 ·')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '开始录制'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '停止录制')
    $chartCounterPattern = '界面累计绘制 ([0-9]+) 降采样 ([0-9]+)'
    $counterStart = Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $chartCounterPattern 'chart work counters'
    $counterBase = [regex]::Match($counterStart.Text, $chartCounterPattern)
    if ([int64]$counterBase.Groups[1].Value -le 0 -or [int64]$counterBase.Groups[2].Value -le 0) {
        throw 'Chart work counters never advanced before hiding the chart'
    }
    $hiddenBefore = Invoke-OpenApeJson $cliPath $restarted.Port 'metrics'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '分组与共轴'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '新建组')
    Enter-EditorInput $UiRecord $DaemonRecord $Window '新分组名称' '动力'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '新建组'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已新建分组“动力”')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '已选加入目标组'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '动力 (2)')
    Enter-EditorInput $UiRecord $DaemonRecord $Window '新分组名称' '辅助'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '新建组'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已新建分组“辅助”')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '组降序'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '分组已按名称降序')
    $auxRow = Wait-UiaText $UiRecord $DaemonRecord $Window '辅助 · 0 路'
    $powerRow = Wait-UiaText $UiRecord $DaemonRecord $Window '动力 · 2 路'
    if ($auxRow.Rect.Y -ge $powerRow.Rect.Y) { throw 'Descending group sort did not place 辅助 before 动力' }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '组升序'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '分组已按名称升序')
    $powerRow = Wait-UiaText $UiRecord $DaemonRecord $Window '动力 · 2 路'
    $auxRow = Wait-UiaText $UiRecord $DaemonRecord $Window '辅助 · 0 路'
    if ($powerRow.Rect.Y -ge $auxRow.Rect.Y) { throw 'Ascending group sort did not place 动力 before 辅助' }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '动力 (2)'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '目标组内降序'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '动力成员已按信号 ID 降序')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '目标组内升序'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '动力成员已按信号 ID 升序')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '按组共轴'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已按组共轴 2 路')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '拆轴本组'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已拆轴本组 2 路（涉及 2 路）')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '已选共轴'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已选共轴 2 路')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '已选拆轴'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已选拆轴 2 路（涉及 2 路）')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '折叠'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '展开')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '展开'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '折叠')
    Key-EditorWindow $UiRecord $DaemonRecord $Window 27
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '动力 · 2 路')
    $counterEnd = Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $chartCounterPattern 'chart work counters after group changes'
    if ([regex]::Match($counterEnd.Text, $chartCounterPattern).Value -cne $counterBase.Value) {
        throw "Hidden chart still working: $($counterBase.Value) to $($counterEnd.Text)"
    }
    Log -Level PASS -Message "Hidden chart counters stayed fixed: $($counterBase.Value)"
    $hiddenAfter = Invoke-OpenApeJson $cliPath $restarted.Port 'metrics'
    if ([int64](JsonField $hiddenAfter 'daq_frames_total') -le [int64](JsonField $hiddenBefore 'daq_frames_total')) {
        throw 'DAQ stopped while the chart was hidden and groups were edited'
    }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '停止录制'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '返回实时  F6')
    $hiddenRecord = Wait-UiaText $UiRecord $DaemonRecord $Window '末段回放 · 接收' 20
    $hiddenMatch = [regex]::Match($hiddenRecord.Text, '末段回放 · 接收 ([0-9]+) 写入 ([0-9]+) 暂停 ([0-9]+) 丢弃 ([0-9]+)')
    if (-not $hiddenMatch.Success -or [int64]$hiddenMatch.Groups[1].Value -le 0 -or
        [int64]$hiddenMatch.Groups[2].Value -le 0 -or [int64]$hiddenMatch.Groups[4].Value -ne 0) {
        throw "Hidden-chart recording did not continue cleanly: $($hiddenRecord.Text)"
    }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '返回实时  F6'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '录制窗口  F6')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '显示图表'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '隐藏图表')
    Log -Level PASS -Message 'Grouped, sorted, collapsed, shared and split signals while hidden-chart DAQ/recording continued'

    # P10.07: real pointer drag to the left dock zone with acquisition, recording, lease and draft continuity.
    Click-UiaLabel $UiRecord $DaemonRecord $Window '标定页'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '申请写权'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已取得写权')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '标定量符号'
    foreach ($character in 'cal_axis_y'.ToCharArray()) { Char-EditorWindow $UiRecord $DaemonRecord $Window ([int]$character) }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '读取并替换草稿'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '批量填值')
    Enter-EditorInput $UiRecord $DaemonRecord $Window '批量填值' '5'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '全选'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已选择 cal_axis_y 全表 4 格')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '填充所选'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已填充 4 格')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_axis_y 行 1 列 1，原始 0，暂存 5')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '观测'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '浮动标定'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '停靠标定')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '开始录制'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '停止录制')
    $layoutBefore = Invoke-OpenApeJson $cliPath $restarted.Port 'metrics'
    $client = [SmokeWindow]::ClientSize($Window)
    if ($client.Length -ne 2) { throw 'GetClientRect failed before real calibration drag' }
    Drag-UiaLabelTo $UiRecord $DaemonRecord $Window '标定 · 拖动' 12 ([int]($client[1] / 2))
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '浮动标定')
    Start-Sleep -Milliseconds 300
    if (Find-UiaElement $Window '停靠标定') { throw 'Pointer drag to the left edge did not dock the floating calibration panel' }
    $layoutPath = Join-Path $StateDir 'desktop-layout.v1'
    $layoutText = [IO.File]::ReadAllText($layoutPath, [Text.Encoding]::UTF8)
    if ($layoutText -notmatch '(?m)^surface=docked\r?$' -or
        $layoutText -notmatch '(?m)^dock_side=left\r?$') {
        throw 'Pointer drag did not dock calibration in the left split'
    }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '观测'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '停止录制')
    $layoutAfter = Invoke-OpenApeJson $cliPath $restarted.Port 'metrics'
    if ([int64](JsonField $layoutAfter 'daq_frames_total') -le [int64](JsonField $layoutBefore 'daq_frames_total')) {
        throw 'DAQ stopped while dragging/docking and switching views'
    }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '标定页'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '查询写权与标定量')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_axis_y 行 1 列 1，原始 0，暂存 5')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '查询写权与标定量'
    $leaseText = Wait-UiaText $UiRecord $DaemonRecord $Window '写权: human:desktop@'
    if ($leaseText.Text -notmatch '剩余 [0-9]+ ms') { throw 'Lease holder did not expose remaining TTL' }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '混合页'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '停止录制')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '停止录制'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '返回实时  F6')
    $layoutRecord = Wait-UiaText $UiRecord $DaemonRecord $Window '末段回放 · 接收' 20
    $layoutMatch = [regex]::Match($layoutRecord.Text, '末段回放 · 接收 ([0-9]+) 写入 ([0-9]+) 暂停 ([0-9]+) 丢弃 ([0-9]+)')
    if (-not $layoutMatch.Success -or [int64]$layoutMatch.Groups[1].Value -le 0 -or
        [int64]$layoutMatch.Groups[2].Value -le 0 -or [int64]$layoutMatch.Groups[4].Value -ne 0) {
        throw "Recording did not continue across float/dock and view changes: $($layoutRecord.Text)"
    }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '返回实时  F6'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '录制窗口  F6')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '标定页'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '查询写权与标定量')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '清空选量'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '释放写权'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已释放写权')
    Log -Level PASS -Message 'Real pointer drag docked calibration while DAQ, recording, lease and staged grid survived'

    Start-Sleep -Milliseconds 500
    Key-EditorWindow $UiRecord $DaemonRecord $Window 115
    Start-Sleep -Milliseconds 800
    [void](FrameColors $Window $editorPath)
    Click-UiaLabel $UiRecord $DaemonRecord $Window '申请写权'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '标定量符号'
    foreach ($character in 'cal_kp'.ToCharArray()) { Char-EditorWindow $UiRecord $DaemonRecord $Window ([int]$character) }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '读取并替换草稿'
    [void](FrameColors $Window $readPath)
    Click-UiaLabel $UiRecord $DaemonRecord $Window '标定物理值草稿'
    Key-EditorWindow $UiRecord $DaemonRecord $Window 8
    Char-EditorWindow $UiRecord $DaemonRecord $Window 54
    Click-UiaLabel $UiRecord $DaemonRecord $Window '核对批次'
    [void](FrameColors $Window $confirmPath)
    $beforeConfirm = @(Read-Audit $auditPath)
    if ($beforeConfirm.Count -ne 0) { throw "VerifyEditor wrote an audit entry before final confirmation ($($beforeConfirm.Count) found)" }
    Log -Level PASS -Message 'Editor audit empty before final confirmation'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '确认写入'
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    $entries = @(); $parseError = $null
    do {
        try { $entries = @(Read-Audit $auditPath); $parseError = $null }
        catch { $entries = @(); $parseError = $_.Exception.Message }
        if ($entries.Count -ge 1) { break }
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($entries.Count -lt 1) {
        $detail = if ($parseError) { ": $parseError" } else { '' }
        throw "VerifyEditor did not observe a write-audit entry after final confirmation$detail"
    }
    Start-Sleep -Milliseconds 300
    $entries = @(Read-Audit $auditPath)
    if ($entries.Count -ne 1) { throw "VerifyEditor expected exactly one audit entry, got $($entries.Count)" }
    $entry = $entries[0]
    $symbol = JsonField $entry 'symbol'; $before = JsonField $entry 'before'; $after = JsonField $entry 'after'
    if ($symbol -cne 'cal_kp' -or $before -ne '0000c03f' -or $after -ne 'cdcccc3f') {
        throw "VerifyEditor audit mismatch: symbol=$symbol before=$before after=$after"
    }
    [void](FrameColors $Window $resultPath)
    Log -Level PASS -Message "Editor audit verified symbol=$symbol before=$before after=$after"
    # Close with a live grid so destruction of cell subscriptions is exercised.
    Click-UiaLabel $UiRecord $DaemonRecord $Window '清空选量'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '标定量符号'
    foreach ($character in 'cal_axis_x'.ToCharArray()) { Char-EditorWindow $UiRecord $DaemonRecord $Window ([int]$character) }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '读取并替换草稿'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '批量填值')

    # P10.09: Curve/Map inputs stay isolated; real lease expiry preserves the stale baseline and blocks external overwrite.
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_axis_x 行 1 列 1，原始 0，暂存 0')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '曲线预览'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_axis_x · 曲线预览 · 单位 -')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '全选'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_axis_x · 曲线预览 · 单位 - · 已选 3 格')
    Enter-EditorInput $UiRecord $DaemonRecord $Window '批量填值' '7'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '填充所选'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已填充 3 格')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_axis_x 行 1 列 1，原始 0，暂存 7')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_axis_x · 曲线预览 · 单位 - · 已选 3 格')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '差异预览'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '差异预览已展开；确认写入前设备不会收到修改')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_axis_x 行 1 列 1：0 → 7')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '撤销批量'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已更新 3 格')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_axis_x 行 1 列 1，原始 0，暂存 0')
    [void](FrameColors $Window "$Prefix.curve-preview.png")

    Click-UiaLabel $UiRecord $DaemonRecord $Window '释放写权'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已释放写权')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '查询写权与标定量'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '标定量:')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '写权: 空闲')
    foreach ($label in @('查询写权与标定量', '申请写权', '释放写权', '读取并替换草稿')) {
        [void](Wait-UiaEnabled $UiRecord $DaemonRecord $Window $label)
    }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '申请写权'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已取得写权')
    $leaseStarted = [DateTime]::UtcNow
    Click-UiaLabel $UiRecord $DaemonRecord $Window '查询写权与标定量'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '标定量:')
    $leaseText = Wait-UiaText $UiRecord $DaemonRecord $Window '写权: human:desktop@'
    if ($leaseText.Text -notmatch '剩余 [0-9]+ ms') { throw 'Lease holder did not expose remaining TTL before the Map read' }

    Click-UiaLabel $UiRecord $DaemonRecord $Window '清空选量'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '标定量符号'
    foreach ($character in 'cal_map'.ToCharArray()) { Char-EditorWindow $UiRecord $DaemonRecord $Window ([int]$character) }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '读取并替换草稿'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1，原始 1，暂存 1')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '热力图预览'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map · 热力图 · 4×3 · 单位 -')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '全选'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map · 热力图 · 4×3 · 单位 - · 已选 12 格')
    Enter-EditorInput $UiRecord $DaemonRecord $Window '批量填值' '88'
    Click-UiaLabel $UiRecord $DaemonRecord $Window '填充所选'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已填充 12 格')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1，原始 1，暂存 88')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '差异预览'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '差异预览已展开；确认写入前设备不会收到修改')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1：1 → 88')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '撤销批量'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已更新 12 格')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1，原始 1，暂存 1')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map · 热力图 · 4×3 · 单位 - · 已选 12 格')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '填充所选'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已填充 12 格')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1，原始 1，暂存 88')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1：1 → 88')
    [void](FrameColors $Window "$Prefix.map-preview.png")
    Click-UiaLabel $UiRecord $DaemonRecord $Window '三维'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map · 三维视图 · 4×3 · 单位 - · 已选 12 格')
    [void](FrameColors $Window "$Prefix.map-surface.png")
    Click-UiaLabel $UiRecord $DaemonRecord $Window '三维'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map · 热力图 · 4×3 · 单位 - · 已选 12 格')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1，原始 1，暂存 88')

    $beforeExpiry = @(Read-Audit $auditPath)
    if ($beforeExpiry.Count -ne 1) { throw "Expected one prior audit before lease expiry, got $($beforeExpiry.Count)" }

    $leaseDeadline = $leaseStarted.AddSeconds(31)
    while ([DateTime]::UtcNow -lt $leaseDeadline) {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        Start-Sleep -Milliseconds 500
    }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '查询写权与标定量'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '标定量:')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '写权: 空闲')
    foreach ($label in @('查询写权与标定量', '申请写权', '释放写权', '读取并替换草稿')) {
        [void](Wait-UiaEnabled $UiRecord $DaemonRecord $Window $label)
    }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '读取并替换草稿'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '写权已过期，未读取；本地草稿已保留，请重新申请写权后再读取。' 15)
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1，原始 1，暂存 88')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1：1 → 88')

    $beforeExternal = @(Read-Audit $auditPath)
    if ($beforeExternal.Count -ne 1) { throw "Expected one prior audit before external write, got $($beforeExternal.Count)" }
    $external = Invoke-OpenApeCommand $cliPath $restarted.Port 'write --channel demo --address 0x2060 --data 00001041'
    if ($external.ExitCode -ne 0) {
        throw "External CLI write failed with exit code $($external.ExitCode): $($external.Stderr)"
    }
    $externalRead = Invoke-OpenApeJson $cliPath $restarted.Port 'read --channel demo --address 0x2060 --len 4'
    $externalData = JsonField $externalRead 'data_hex'
    if ($externalData -cne '00 00 10 41') {
        throw "External CLI readback mismatch: data_hex=$externalData"
    }
    $deadline = [DateTime]::UtcNow.AddSeconds(8)
    $externalEntries = @()
    do {
        $externalEntries = @(Read-Audit $auditPath)
        if ($externalEntries.Count -ge 2) { break }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($externalEntries.Count -ne 2) { throw "External CLI write expected two audits, got $($externalEntries.Count)" }
    $externalEntry = $externalEntries[1]
    $externalAddress = JsonField $externalEntry 'address'
    $externalBefore = JsonField $externalEntry 'before'
    $externalAfter = JsonField $externalEntry 'after'
    if ($externalAddress -cne '0x00002060' -or $externalBefore -cne '0000803f' -or $externalAfter -cne '00001041') {
        throw "External audit mismatch: address=$externalAddress before=$externalBefore after=$externalAfter"
    }

    Click-UiaLabel $UiRecord $DaemonRecord $Window '申请写权'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已取得写权')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '查询写权与标定量'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '标定量:')
    $renewedLease = Wait-UiaText $UiRecord $DaemonRecord $Window '写权: human:desktop@'
    if ($renewedLease.Text -notmatch '剩余 [0-9]+ ms') { throw 'Renewed lease did not expose remaining TTL' }
    Click-UiaLabel $UiRecord $DaemonRecord $Window '核对批次'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '将向当前 ECU 写入以下暂存修改（原始 → 暂存）')
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '确认写入')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1：1 → 88')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '确认写入'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 的设备值已在本地编辑期间被外部修改，存在冲突，已阻止覆盖' 15)
    [void](Wait-UiaElement $UiRecord $DaemonRecord $Window '核对批次')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1，原始 1，暂存 88')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1：1 → 88')
    $afterConflict = @(Read-Audit $auditPath)
    if ($afterConflict.Count -ne 2) { throw "Conflicting desktop commit changed audit count to $($afterConflict.Count)" }
    [void](FrameColors $Window "$Prefix.map-conflict.png")

    Click-UiaLabel $UiRecord $DaemonRecord $Window '释放写权'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '已释放写权')
    Click-UiaLabel $UiRecord $DaemonRecord $Window '查询写权与标定量'
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '标定量:')
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window '写权: 空闲')
    foreach ($label in @('查询写权与标定量', '申请写权', '释放写权', '读取并替换草稿')) {
        [void](Wait-UiaEnabled $UiRecord $DaemonRecord $Window $label)
    }
    [void](Wait-UiaText $UiRecord $DaemonRecord $Window 'cal_map 行 1 列 1，原始 1，暂存 88')
    Log -Level PASS -Message 'Curve/Map previews, isolated inputs, real 30s lease expiry, lease buttons and external-change conflict verified'

    [void](FrameColors $Window "$Prefix.grid-before-close.png")
    Log -Level PASS -Message "VerifyEditor screenshots: $editorPath, $readPath, $confirmPath, $resultPath"
}
function Verify-Advanced([string]$UiPath, [string]$CliPath, [string]$Prefix) {
    $advancedState = "$Prefix.advanced-state"
    if (Test-Path -LiteralPath $advancedState) { throw "VerifyAdvanced state directory already exists: $advancedState" }
    [void](New-Item -ItemType Directory -Path $advancedState)
    Log "VerifyAdvanced state directory $advancedState"
    $advancedArgs = '--demo --state-dir "{0}"' -f $advancedState
    $previous = $env:OPENAPE_RECORDINGS
    $env:OPENAPE_RECORDINGS = $advancedState
    try {
        $advanced = Start-VerifiedUi 'VerifyAdvanced demo' $UiPath $advancedArgs "$Prefix.advanced"
    } finally {
        $env:OPENAPE_RECORDINGS = $previous
    }
    try {
        Assert-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window
        $project = Invoke-OpenApeJson $CliPath $advanced.Port 'project'
        $ids = @(JsonItems (JsonProperty $project 'measurements') | ForEach-Object { [string]$_.id })
        foreach ($expected in @('xcp:obs_flags', 'xcp:obs_rpm')) {
            if ($ids -notcontains $expected) { throw "VerifyAdvanced demo project is missing $expected" }
        }
        $deadline = [DateTime]::UtcNow.AddSeconds(20); $frames = [int64]0
        do {
            $progress = Get-AdvancedMetrics $CliPath $advanced.Port 'VerifyAdvanced warmup'
            $frames = $progress.Frames
            if ($frames -ge 300) { break }
            Assert-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window
            Start-Sleep -Milliseconds 150
        } while ([DateTime]::UtcNow -lt $deadline)
        if ($frames -lt 300) { throw "VerifyAdvanced demo produced only $frames DAQ frames during warmup" }
        Start-Sleep -Milliseconds 400

        $size = [SmokeWindow]::ClientSize($advanced.Window)
        if ($size.Length -ne 2) { throw 'VerifyAdvanced GetClientRect failed' }
        $scale = ([double]$size[0]) / 1320.0
        $toolbarY = [int][Math]::Round(69.0 * $scale)
        $rowX = [int][Math]::Round(160.0 * $scale)
        $firstRowY = [int][Math]::Round(242.0 * $scale)
        $secondRowY = [int][Math]::Round(274.0 * $scale)
        $pauseX = [int][Math]::Round(476.0 * $scale)
        Click-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $rowX $firstRowY
        Click-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $rowX $secondRowY
        Start-Sleep -Milliseconds 700
        $independentPath = "$Prefix.advanced-independent.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $independentPath
        $independentPalette = Assert-CurvePalette $independentPath @(0, 1) 'VerifyAdvanced initial curves'
        Assert-CurveSeparation $independentPalette 'VerifyAdvanced initial curves'
        Log -Level PASS -Message "VerifyAdvanced selected dashboard demo channels: two independent curves, screenshot $independentPath"

        $beforePause = Get-AdvancedMetrics $CliPath $advanced.Port 'VerifyAdvanced before pause'
        Click-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $pauseX $toolbarY
        $pausedOne = "$Prefix.advanced-paused-1.png"; $pausedTwo = "$Prefix.advanced-paused-2.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $pausedOne
        Start-Sleep -Milliseconds 900
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $pausedTwo
        $afterPause = Get-AdvancedMetrics $CliPath $advanced.Port 'VerifyAdvanced paused'
        if ($afterPause.Frames -le $beforePause.Frames + 10) {
            throw "VerifyAdvanced preview pause stopped DAQ reception: before=$($beforePause.Frames) after=$($afterPause.Frames)"
        }
        $regionY = [int][Math]::Round(118.0 * $scale)
        $statusHeight = [int][Math]::Round(36.0 * $scale)
        $regionHeight = [int]$size[1] - $statusHeight - $regionY
        $pausedHashOne = Get-ImageRegionHash $pausedOne 0 $regionY ([int]$size[0]) $regionHeight
        $pausedHashTwo = Get-ImageRegionHash $pausedTwo 0 $regionY ([int]$size[0]) $regionHeight
        if ($pausedHashOne -ne $pausedHashTwo) {
            throw "VerifyAdvanced paused preview changed while DAQ continued: $pausedHashOne != $pausedHashTwo"
        }
        $pausedPalette = Assert-CurvePalette $pausedTwo @(0, 1) 'VerifyAdvanced paused curves'
        Assert-CurveSeparation $pausedPalette 'VerifyAdvanced paused curves'
        Log -Level PASS -Message "VerifyAdvanced preview paused: content frozen while frames advanced $($beforePause.Frames)->$($afterPause.Frames); screenshots $pausedOne, $pausedTwo"

        Click-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $pauseX $toolbarY
        $resumedOne = "$Prefix.advanced-resumed-1.png"; $resumedTwo = "$Prefix.advanced-resumed-2.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $resumedOne
        Start-Sleep -Milliseconds 500
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $resumedTwo
        $afterResume = Get-AdvancedMetrics $CliPath $advanced.Port 'VerifyAdvanced resumed'
        if ($afterResume.Frames -le $afterPause.Frames + 10) {
            throw "VerifyAdvanced resumed preview did not continue receiving frames: $($afterPause.Frames)->$($afterResume.Frames)"
        }
        $resumedHashOne = Get-ImageRegionHash $resumedOne 0 $regionY ([int]$size[0]) $regionHeight
        $resumedHashTwo = Get-ImageRegionHash $resumedTwo 0 $regionY ([int]$size[0]) $regionHeight
        if ($resumedHashOne -eq $pausedHashTwo) { throw 'VerifyAdvanced preview resume did not replace the frozen snapshot' }
        if ($resumedHashTwo -eq $resumedHashOne) { throw 'VerifyAdvanced resumed preview did not keep updating' }
        $resumedPalette = Assert-CurvePalette $resumedTwo @(0, 1) 'VerifyAdvanced resumed curves'
        Assert-CurveSeparation $resumedPalette 'VerifyAdvanced resumed curves'
        Log -Level PASS -Message "VerifyAdvanced preview resumed and updated: frames $($afterPause.Frames)->$($afterResume.Frames); screenshots $resumedOne, $resumedTwo"

        Click-UiaLabel $advanced.Ui $advanced.Daemon $advanced.Window '加入共轴'
        $sharedOnePath = "$Prefix.advanced-shared-one.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $sharedOnePath
        $sharedOnePalette = Assert-CurvePalette $sharedOnePath @(0, 1) 'VerifyAdvanced one shared curve'
        Assert-CurveSeparation $sharedOnePalette 'VerifyAdvanced one shared curve'
        Click-UiaLabel $advanced.Ui $advanced.Daemon $advanced.Window '加入共轴'
        $sharedPath = "$Prefix.advanced-shared.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $sharedPath
        $sharedPalette = Assert-CurvePalette $sharedPath @(0, 1) 'VerifyAdvanced shared curves'
        $sharedGap = [Math]::Max($sharedPalette.MinY[1] - $sharedPalette.MaxY[0], $sharedPalette.MinY[0] - $sharedPalette.MaxY[1])
        if ($sharedGap -gt 8) { throw "VerifyAdvanced shared curves did not share one chart: vertical gap $sharedGap, color0 y=$($sharedPalette.MinY[0])..$($sharedPalette.MaxY[0]), color1 y=$($sharedPalette.MinY[1])..$($sharedPalette.MaxY[1])" }
        if ((Get-FileHash $sharedPath).Hash -eq (Get-FileHash $sharedOnePath).Hash) { throw 'VerifyAdvanced adding second curve to shared axis had no visual effect' }
        Log -Level PASS -Message "VerifyAdvanced shared both curves: overlap y=$($sharedPalette.MinY[0])..$($sharedPalette.MaxY[0]); screenshots $sharedOnePath, $sharedPath"

        Click-UiaLabel $advanced.Ui $advanced.Daemon $advanced.Window '移出共轴'
        $unsharedOnePath = "$Prefix.advanced-unshared-one.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $unsharedOnePath
        $unsharedOnePalette = Assert-CurvePalette $unsharedOnePath @(0, 1) 'VerifyAdvanced one unshared curve'
        Assert-CurveSeparation $unsharedOnePalette 'VerifyAdvanced one unshared curve'
        if ((Get-FileHash $unsharedOnePath).Hash -eq (Get-FileHash $sharedPath).Hash) { throw 'VerifyAdvanced first unshare had no visual effect' }
        Click-UiaLabel $advanced.Ui $advanced.Daemon $advanced.Window '移出共轴'
        $unsharedPath = "$Prefix.advanced-unshared.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $unsharedPath
        $unsharedPalette = Assert-CurvePalette $unsharedPath @(0, 1) 'VerifyAdvanced unshared curves'
        Assert-CurveSeparation $unsharedPalette 'VerifyAdvanced unshared curves'
        if (-not ($unsharedPalette.MaxY[0] -lt $unsharedPalette.MinY[1])) {
            throw "VerifyAdvanced exiting shared axis did not restore independent order: color0 y=$($unsharedPalette.MinY[0])..$($unsharedPalette.MaxY[0]), color1 y=$($unsharedPalette.MinY[1])..$($unsharedPalette.MaxY[1])"
        }
        if ((Get-FileHash $unsharedPath).Hash -eq (Get-FileHash $unsharedOnePath).Hash) { throw 'VerifyAdvanced second unshare had no visual effect' }
        Log -Level PASS -Message "VerifyAdvanced exited shared axis back to independent lanes; screenshots $unsharedOnePath, $unsharedPath"

        Click-UiaLabel $advanced.Ui $advanced.Daemon $advanced.Window '+ 新建工况'
        $newPagePath = "$Prefix.advanced-page2-empty.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $newPagePath
        $newPagePalette = Get-CurvePaletteHits $newPagePath
        if ($newPagePalette.Total -ne 0) { throw "VerifyAdvanced new page should be empty, found $($newPagePalette.Total) curve pixels" }
        Log -Level PASS -Message "VerifyAdvanced created empty page 2; screenshot $newPagePath"

        Click-UiaLabel $advanced.Ui $advanced.Daemon $advanced.Window '上一页'
        $copySourcePath = "$Prefix.advanced-copy-source.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $copySourcePath
        $copySourcePalette = Assert-CurvePalette $copySourcePath @(0, 1) 'VerifyAdvanced copy source page'
        Assert-CurveSeparation $copySourcePalette 'VerifyAdvanced copy source page'
        Click-UiaLabel $advanced.Ui $advanced.Daemon $advanced.Window '复制到下一页'
        $copyDestPath = "$Prefix.advanced-copy-page2.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $copyDestPath
        $copyDestPalette = Assert-CurvePalette $copyDestPath @(0, 1) 'VerifyAdvanced copy target page'
        Assert-CurveSeparation $copyDestPalette 'VerifyAdvanced copy target page'
        Click-UiaLabel $advanced.Ui $advanced.Daemon $advanced.Window '上一页'
        $copyRetainedPath = "$Prefix.advanced-copy-retained.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $copyRetainedPath
        $copyRetainedPalette = Assert-CurvePalette $copyRetainedPath @(0, 1) 'VerifyAdvanced copy source retained'
        Assert-CurveSeparation $copyRetainedPalette 'VerifyAdvanced copy source retained'
        Click-UiaLabel $advanced.Ui $advanced.Daemon $advanced.Window '移到下一页'
        $moveDestPath = "$Prefix.advanced-move-page2.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $moveDestPath
        $moveDestPalette = Assert-CurvePalette $moveDestPath @(0, 1) 'VerifyAdvanced move target page'
        Assert-CurveSeparation $moveDestPalette 'VerifyAdvanced move target page'
        Click-UiaLabel $advanced.Ui $advanced.Daemon $advanced.Window '上一页'
        $moveSourcePath = "$Prefix.advanced-move-source-empty.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $moveSourcePath
        $moveSourcePalette = Get-CurvePaletteHits $moveSourcePath
        if ($moveSourcePalette.Total -ne 0) { throw "VerifyAdvanced move should empty the source page, found $($moveSourcePalette.Total) curve pixels" }
        Click-UiaLabel $advanced.Ui $advanced.Daemon $advanced.Window '下一页'
        $finalLivePath = "$Prefix.advanced-live-before-save.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $finalLivePath
        $finalLivePalette = Assert-CurvePalette $finalLivePath @(0, 1) 'VerifyAdvanced final live page'
        Assert-CurveSeparation $finalLivePalette 'VerifyAdvanced final live page'
        Log -Level PASS -Message "VerifyAdvanced new page, copy-to-next deduplication, move-to-next and empty source verified; screenshots $newPagePath, $copySourcePath, $copyDestPath, $copyRetainedPath, $moveDestPath, $moveSourcePath, $finalLivePath"

        $existingCaptures = @(Get-ChildItem -LiteralPath $advancedState -Directory -Filter 'capture-*' -ErrorAction SilentlyContinue)
        if ($existingCaptures.Count -ne 0) { throw "VerifyAdvanced expected no capture directory before dual F6, found $($existingCaptures.Count)" }
        Key-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window 0x75
        $captureDir = $null; $deadline = [DateTime]::UtcNow.AddSeconds(10)
        do {
            $captures = @(Get-ChildItem -LiteralPath $advancedState -Directory -Filter 'capture-*' -ErrorAction SilentlyContinue)
            if ($captures.Count -gt 1) { throw "VerifyAdvanced single F6 created $($captures.Count) capture directories" }
            if ($captures.Count -eq 1) {
                $manifestCandidate = Join-Path $captures[0].FullName 'manifest.json'
                $track0Candidate = Join-Path $captures[0].FullName 'track-0.mf4'
                $track1Candidate = Join-Path $captures[0].FullName 'track-1.mf4'
                if ((Test-Path -LiteralPath $manifestCandidate -PathType Leaf) -and
                    (Test-Path -LiteralPath $track0Candidate -PathType Leaf) -and
                    (Test-Path -LiteralPath $track1Candidate -PathType Leaf)) {
                    $captureDir = $captures[0].FullName; break
                }
            }
            Assert-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window
            Start-Sleep -Milliseconds 200
        } while ([DateTime]::UtcNow -lt $deadline)
        if (-not $captureDir) { throw 'VerifyAdvanced dual F6 did not write manifest.json with both MF4 tracks' }
        $captureFiles = @(Get-ChildItem -LiteralPath $captureDir -Force)
        $captureNames = @($captureFiles | ForEach-Object { $_.Name })
        if ($captureFiles.Count -ne 3) { throw "VerifyAdvanced capture directory has $($captureFiles.Count) entries: $($captureNames -join ',')" }
        foreach ($expectedName in @('manifest.json', 'track-0.mf4', 'track-1.mf4')) {
            if ($captureNames -cnotcontains $expectedName) { throw "VerifyAdvanced capture directory is missing $expectedName" }
        }
        $manifest = Assert-AdvancedManifest $captureDir
        $flagsTrack = Assert-AdvancedMf4 (Join-Path $captureDir $manifest.Tracks[0].Path) $manifest.Tracks[0].Id 100.0 1000.0
        $rpmTrack = Assert-AdvancedMf4 (Join-Path $captureDir $manifest.Tracks[1].Path) $manifest.Tracks[1].Id 800.0 6000.0
        Log -Level PASS -Message ("VerifyAdvanced dual F6 manifest and MF4 data verified: {0} samples values={1}..{2}; {3} samples values={4}..{5}; directory {6}" -f `
            $flagsTrack.Samples, $flagsTrack.MinimumValue, $flagsTrack.MaximumValue,
            $rpmTrack.Samples, $rpmTrack.MinimumValue, $rpmTrack.MaximumValue, $captureDir)

        Start-Sleep -Milliseconds 800
        $offlinePath = "$Prefix.advanced-offline.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $offlinePath
        $offlinePalette = Assert-CurvePalette $offlinePath @(0, 1) 'VerifyAdvanced dual MF4 playback'
        $offlineGap = [Math]::Max($offlinePalette.MinY[1] - $offlinePalette.MaxY[0], $offlinePalette.MinY[0] - $offlinePalette.MaxY[1])
        if ($offlineGap -gt 8) { throw "VerifyAdvanced MF4 playback did not draw both channels in one chart: vertical gap $offlineGap, color0 y=$($offlinePalette.MinY[0])..$($offlinePalette.MaxY[0]), color1 y=$($offlinePalette.MinY[1])..$($offlinePalette.MaxY[1])" }
        if ((Get-FileHash $offlinePath).Hash -eq (Get-FileHash $finalLivePath).Hash) { throw 'VerifyAdvanced dual MF4 playback had no visual effect' }
        Log -Level PASS -Message "VerifyAdvanced reopened both MF4 channels in playback: screenshot $offlinePath"

        Key-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window 0x75
        Start-Sleep -Milliseconds 600
        $liveAgainPath = "$Prefix.advanced-live-again.png"
        Capture-AdvancedWindow $advanced.Ui $advanced.Daemon $advanced.Window $liveAgainPath
        $liveAgainPalette = Assert-CurvePalette $liveAgainPath @(0, 1) 'VerifyAdvanced returned live'
        Assert-CurveSeparation $liveAgainPalette 'VerifyAdvanced returned live'
        if ((Get-FileHash $liveAgainPath).Hash -eq (Get-FileHash $offlinePath).Hash) { throw 'VerifyAdvanced returning to live view had no visual effect' }
        $capturesAfterReturn = @(Get-ChildItem -LiteralPath $advancedState -Directory -Filter 'capture-*' -ErrorAction SilentlyContinue)
        if ($capturesAfterReturn.Count -ne 1) { throw "VerifyAdvanced returning from playback created $($capturesAfterReturn.Count) capture directories" }
        Log -Level PASS -Message "VerifyAdvanced returned from multi-track playback to live view: screenshot $liveAgainPath"
        Log -Level PASS -Message "VerifyAdvanced screenshots: $independentPath, $pausedOne, $pausedTwo, $resumedOne, $resumedTwo, $sharedOnePath, $sharedPath, $unsharedOnePath, $unsharedPath, $newPagePath, $copySourcePath, $copyDestPath, $copyRetainedPath, $moveDestPath, $moveSourcePath, $finalLivePath, $offlinePath, $liveAgainPath"
    } finally {
        Stop-VerifiedUi $advanced
    }
}
function Get-TimelineReadbackTime([string]$Text, [string]$Label) {
    $match = [regex]::Match($Text, '(?m)^回读时间: ([0-9]+) µs\r?$')
    if (-not $match.Success) { throw "$Label did not return a verified readback timestamp" }
    return [int64]$match.Groups[1].Value
}

function Invoke-TimelineApprovedWrite($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$CliPath, [string]$Prefix, [string]$Name, [string]$Symbol, [double]$Expected, [double]$Value, [string]$BeforeHex, [string]$AfterHex, [string]$AuditPath, [string]$ActorPattern, [int]$AuditCount) {
    $approval = Start-ArchiveMcpApproval $UiRecord $DaemonRecord $Window $CliPath $Prefix $Name 'calibration_write' @{
        symbol = $Symbol; expected = $Expected; value = $Value
    }
    try {
        $response = Complete-ArchiveMcpApproval $UiRecord $DaemonRecord $Window $approval
    } finally {
        Stop-ArchiveMcpAttempt $approval
    }
    if ($response.IsError) { throw "Timeline $Name calibration_write failed: $($response.Text)" }
    $readbackUs = Get-TimelineReadbackTime $response.Text $Name
    $deadline = [DateTime]::UtcNow.AddSeconds(10); $entries = @()
    do {
        try { $entries = @(Read-Audit $AuditPath) } catch { $entries = @() }
        if ($entries.Count -ge $AuditCount) { break }
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    $entries = @(Read-Audit $AuditPath)
    if ($entries.Count -ne $AuditCount) {
        throw "Timeline $Name expected $AuditCount write audit entries, got $($entries.Count)"
    }
    $entry = $entries[$AuditCount - 1]
    if ((JsonField $entry 'actor') -cnotlike $ActorPattern -or
        (JsonField $entry 'symbol') -cne $Symbol -or
        (JsonField $entry 'before') -cne $BeforeHex -or
        (JsonField $entry 'after') -cne $AfterHex) {
        throw "Timeline $Name audit mismatch: actor=$(JsonField $entry 'actor') symbol=$(JsonField $entry 'symbol') before=$(JsonField $entry 'before') after=$(JsonField $entry 'after')"
    }
    return $readbackUs
}

function Wait-TimelineSignalReadout($UiRecord, $DaemonRecord, [IntPtr]$Window, [int64]$TimeUs, [string]$Phase) {
    $numericPattern = '-?(?:[0-9]+(?:\.[0-9]+)?(?:e[+-]?[0-9]+)?)'
    $flagsPattern = '\Axcp:obs_flags: ' + $numericPattern + ' / ' + $numericPattern + '(?: [^@\r\n]+)? @ (?<time>[0-9]+) µs\z'
    $rpmPattern = '\Axcp:obs_rpm: ' + $numericPattern + ' / ' + $numericPattern + '(?: [^@\r\n]+)? @ (?<time>[0-9]+) µs\z'
    $deadline = [DateTime]::UtcNow.AddSeconds(8)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        $flags = Find-UiaTextMatch $Window $flagsPattern
        $rpm = Find-UiaTextMatch $Window $rpmPattern
        if ($null -ne $flags -and $null -ne $rpm) {
            if ($flags.Rect.Top -ge $rpm.Rect.Top) {
                throw "$Phase readout did not keep selected channel order xcp:obs_flags then xcp:obs_rpm"
            }
            $flagsTime = [int64]([regex]::Match($flags.Text, $flagsPattern).Groups['time'].Value)
            $rpmTime = [int64]([regex]::Match($rpm.Text, $rpmPattern).Groups['time'].Value)
            if ($flagsTime -gt $TimeUs -or $rpmTime -gt $TimeUs) {
                throw "$Phase readout sampled after event time: event=$TimeUs flags=$flagsTime rpm=$rpmTime"
            }
            if (($TimeUs - $flagsTime) -gt 2000000 -or ($TimeUs - $rpmTime) -gt 2000000) {
                throw "$Phase readout is stale at event time: event=$TimeUs flags=$flagsTime rpm=$rpmTime"
            }
            return [pscustomobject]@{
                FlagsText = $flags.Text; RpmText = $rpm.Text
                FlagsTime = $flagsTime; RpmTime = $rpmTime
            }
        }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "$Phase marker preview did not expose both selected channel readouts"
}

function Get-TimelineMarkerDetailPattern([int]$Number, [int64]$TimeUs, [string]$Actor, [string]$Before, [string]$After) {
    return '\A事件 #' + $Number + ' · ' + $TimeUs + ' µs · 主通道 · ' + [regex]::Escape($Actor) + ' · [^\r\n]+ · 1 项\r?\ncal_kp\[0\]  ' + [regex]::Escape($Before) + ' → ' + [regex]::Escape($After) + '\z'
}

function Assert-TimelineMarkerPreview($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$Number, [int64]$TimeUs, [string]$Actor, [string]$Before, [string]$After, [string]$Phase) {
    $title = '\A标定标记 #' + $Number + ' · ' + $TimeUs + ' µs · 共 2 个\z'
    $detail = Get-TimelineMarkerDetailPattern $Number $TimeUs $Actor $Before $After
    $previewTitle = '\A标记预览 · ' + $TimeUs + ' µs\z'
    [void](Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $title "$Phase marker title" 10)
    [void](Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $detail "$Phase marker detail" 10)
    [void](Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $previewTitle "$Phase preview title" 10)
    [void](Wait-UiaTextMatch $UiRecord $DaemonRecord $Window '\A2 路 · 按信号顺序\z' "$Phase preview channel count" 10)
    return (Wait-TimelineSignalReadout $UiRecord $DaemonRecord $Window $TimeUs $Phase)
}

function Wait-TimelineFramesAdvance([string]$CliPath, [int]$Port, [int64]$From, [int64]$MinimumDelta, [string]$Phase, [int]$Seconds = 8) {
    $target = $From + $MinimumDelta
    $last = $From
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        $frames = (Get-AdvancedMetrics $CliPath $Port $Phase).Frames
        $last = $frames
        if ($frames -ge $target) { return $frames }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "$Phase did not advance DAQ frames from $From to $target; last=$last"
}

function Get-UiaRectClientBounds([IntPtr]$Window, $Rect) {
    $leftTop = [SmokeWindow]::LocalPoint($Window, [int]([Math]::Floor($Rect.X)), [int]([Math]::Floor($Rect.Y)))
    $rightBottom = [SmokeWindow]::LocalPoint($Window, [int]([Math]::Ceiling($Rect.X + $Rect.Width)), [int]([Math]::Ceiling($Rect.Y + $Rect.Height)))
    if ($leftTop.Length -ne 2 -or $rightBottom.Length -ne 2) { throw 'Client mapping for UIA bounds failed' }
    return [pscustomobject]@{
        Left = [int]$leftTop[0]; Top = [int]$leftTop[1]
        Right = [int]$rightBottom[0]; Bottom = [int]$rightBottom[1]
    }
}

function Get-TimelinePreviewPlotBounds($UiRecord, $DaemonRecord, [IntPtr]$Window, [int64]$TimeUs, [string]$Phase) {
    $numericPattern = '-?(?:[0-9]+(?:\.[0-9]+)?(?:e[+-]?[0-9]+)?)'
    $title = Wait-UiaTextMatch $UiRecord $DaemonRecord $Window ('\A标记预览 · ' + $TimeUs + ' µs\z') "$Phase preview plot title" 10
    $flags = Wait-UiaTextMatch $UiRecord $DaemonRecord $Window ('\Axcp:obs_flags: ' + $numericPattern + ' / ' + $numericPattern + '(?: [^@\r\n]+)? @ [0-9]+ µs\z') "$Phase preview flags row" 10
    $rpm = Wait-UiaTextMatch $UiRecord $DaemonRecord $Window ('\Axcp:obs_rpm: ' + $numericPattern + ' / ' + $numericPattern + '(?: [^@\r\n]+)? @ [0-9]+ µs\z') "$Phase preview rpm row" 10
    $titleBounds = Get-UiaRectClientBounds $Window $title.Rect
    $flagsBounds = Get-UiaRectClientBounds $Window $flags.Rect
    $rpmBounds = Get-UiaRectClientBounds $Window $rpm.Rect
    $size = [SmokeWindow]::ClientSize($Window)
    if ($size.Length -ne 2) { throw 'GetClientRect failed while locating the timeline chart' }
    $plotLeft = $titleBounds.Left + 64
    $plotRight = $flagsBounds.Right - 8
    $plotTop = $rpmBounds.Bottom + 28
    $plotBottom = [int]$size[1] - 75
    if ($plotRight - $plotLeft -lt 240 -or $plotBottom - $plotTop -lt 120) {
        throw "Invalid timeline plot bounds from UIA: $plotLeft,$plotTop-$plotRight,$plotBottom"
    }
    return [pscustomobject]@{
        Left = [int]$plotLeft; Top = [int]$plotTop
        Right = [int]$plotRight; Bottom = [int]$plotBottom
    }
}

function Move-TimelinePointer($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$X, [int]$Y) {
    Assert-EditorWindow $UiRecord $DaemonRecord $Window
    [SmokeWindow]::DpiAware()
    if (-not [SmokeWindow]::Hover($Window, $X, $Y)) { throw "Window pointer message failed at ($X,$Y)" }
    Start-Sleep -Milliseconds 120
}

function Wait-TimelinePointerTime($UiRecord, $DaemonRecord, [IntPtr]$Window, [int64]$Avoid = -1, [int]$Seconds = 6) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        $hit = Find-UiaTextMatch $Window '\A指针 (?<time>[0-9]+) µs\z'
        if ($null -ne $hit) {
            $time = [int64]([regex]::Match($hit.Text, '\A指针 (?<time>[0-9]+) µs\z').Groups['time'].Value)
            if ($Avoid -lt 0 -or $time -ne $Avoid) {
                return [pscustomobject]@{ Time = $time; Hit = $hit }
            }
        }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Timeline hover did not expose a new pointer time; avoided=$Avoid"
}

function Wait-TimelineHoverReadout($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$Number, [int64]$EventTimeUs, [string]$Actor, [string]$Before, [string]$After, [string]$Phase) {
    $numericPattern = '-?(?:[0-9]+(?:\.[0-9]+)?(?:e[+-]?[0-9]+)?)'
    $pointerPattern = '\A指针 (?<time>[0-9]+) µs\z'
    $previewPattern = '\A标记预览 · [0-9]+ µs\z'
    $detailPattern = Get-TimelineMarkerDetailPattern $Number $EventTimeUs $Actor $Before $After
    $flagsPattern = '\Axcp:obs_flags: (?:缺测 · 末次 )?' + $numericPattern + ' / ' + $numericPattern + '(?: [^@\r\n]+)? @ (?<time>[0-9]+) µs\z'
    $rpmPattern = '\Axcp:obs_rpm: (?:缺测 · 末次 )?' + $numericPattern + ' / ' + $numericPattern + '(?: [^@\r\n]+)? @ (?<time>[0-9]+) µs\z'
    $deadline = [DateTime]::UtcNow.AddSeconds(8)
    do {
        Assert-EditorWindow $UiRecord $DaemonRecord $Window
        $entries = @(Get-UiaTextEntries $Window)
        $pointer = @($entries | Where-Object { [regex]::IsMatch($_.Text, $pointerPattern) }) | Select-Object -First 1
        $preview = @($entries | Where-Object { [regex]::IsMatch($_.Text, $previewPattern) })
        $detail = @($entries | Where-Object { [regex]::IsMatch($_.Text, $detailPattern) }) | Select-Object -First 1
        $flags = @($entries | Where-Object { [regex]::IsMatch($_.Text, $flagsPattern) }) | Select-Object -First 1
        $rpm = @($entries | Where-Object { [regex]::IsMatch($_.Text, $rpmPattern) }) | Select-Object -First 1
        if ($null -ne $pointer -and $preview.Count -eq 0 -and $null -ne $detail -and
            $null -ne $flags -and $null -ne $rpm) {
            if ($flags.Rect.Top -ge $rpm.Rect.Top) {
                throw "$Phase window hover did not keep selected channel order xcp:obs_flags then xcp:obs_rpm"
            }
            $pointerTimeUs = [int64]([regex]::Match($pointer.Text, $pointerPattern).Groups['time'].Value)
            $flagsTime = [int64]([regex]::Match($flags.Text, $flagsPattern).Groups['time'].Value)
            $rpmTime = [int64]([regex]::Match($rpm.Text, $rpmPattern).Groups['time'].Value)
            if ($flagsTime -gt $pointerTimeUs -or $rpmTime -gt $pointerTimeUs) {
                throw "$Phase window hover sampled after pointer time: pointer=$pointerTimeUs flags=$flagsTime rpm=$rpmTime"
            }
            if (($pointerTimeUs - $flagsTime) -gt 2000000 -or ($pointerTimeUs - $rpmTime) -gt 2000000) {
                throw "$Phase window hover sample is more than 2 s stale: pointer=$pointerTimeUs flags=$flagsTime rpm=$rpmTime"
            }
            return [pscustomobject]@{
                Time = $pointerTimeUs; PointerText = $pointer.Text; DetailText = $detail.Text
                FlagsText = $flags.Text; RpmText = $rpm.Text
                FlagsTime = $flagsTime; RpmTime = $rpmTime
                FlagsRect = $flags.Rect; RpmRect = $rpm.Rect
            }
        }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "$Phase window hover did not expose pointer time, marker detail and both selected readouts together"
}

function Find-TimelineMarkerHover($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$Number, [int64]$TimeUs, [string]$Actor, [string]$Before, [string]$After, [string]$Phase) {
    $geometry = Get-TimelinePreviewPlotBounds $UiRecord $DaemonRecord $Window $TimeUs $Phase
    $width = $geometry.Right - $geometry.Left
    $y = [Math]::Min($geometry.Bottom - 24, $geometry.Top + 120)
    $x1 = [int]($geometry.Left + $width * 0.25)
    $x2 = [int]($geometry.Left + $width * 0.75)
    Move-TimelinePointer $UiRecord $DaemonRecord $Window $x1 $y
    $first = Wait-TimelinePointerTime $UiRecord $DaemonRecord $Window
    Move-TimelinePointer $UiRecord $DaemonRecord $Window $x2 $y
    $second = Wait-TimelinePointerTime $UiRecord $DaemonRecord $Window $first.Time
    if ($second.Time -le $first.Time) { throw "$Phase pointer time did not increase with X: $($first.Time) -> $($second.Time)" }
    $usPerPixel = ([double]$second.Time - [double]$first.Time) / [double]($x2 - $x1)
    if ([double]::IsNaN($usPerPixel) -or [double]::IsInfinity($usPerPixel) -or $usPerPixel -le 0.0) { throw "$Phase invalid pointer time scale: $usPerPixel" }
    $windowStart = [double]$first.Time - ([double]($x1 - $geometry.Left) * $usPerPixel)
    $target = [int]([Math]::Round([double]$geometry.Left + ([double]$TimeUs - $windowStart) / $usPerPixel, [MidpointRounding]::AwayFromZero))
    $target = [Math]::Max($geometry.Left + 2, [Math]::Min($geometry.Right - 2, $target))
    $detailPattern = Get-TimelineMarkerDetailPattern $Number $TimeUs $Actor $Before $After
    $avoid = $second.Time
    for ($attempt = 0; $attempt -lt 6; $attempt++) {
        Move-TimelinePointer $UiRecord $DaemonRecord $Window $target $y
        $pointer = Wait-TimelinePointerTime $UiRecord $DaemonRecord $Window $avoid
        $avoid = $pointer.Time
        Start-Sleep -Milliseconds 80
        $entries = @(Get-UiaTextEntries $Window)
        $hoverTitle = @($entries | Where-Object { [regex]::IsMatch($_.Text, ('\A指针 ' + $pointer.Time + ' µs\z')) }) | Select-Object -First 1
        $previewVisible = (@($entries | Where-Object { [regex]::IsMatch($_.Text, '\A标记预览 · [0-9]+ µs\z') }).Count -gt 0)
        $detail = @($entries | Where-Object { [regex]::IsMatch($_.Text, $detailPattern) }) | Select-Object -First 1
        if ($null -ne $hoverTitle -and -not $previewVisible -and $null -ne $detail) {
            return [pscustomobject]@{
                Time = $pointer.Time; PointerText = $hoverTitle.Text
                DetailText = $detail.Text; X = $target; Y = $y
            }
        }
        $shift = [int]([Math]::Round(([double]$TimeUs - [double]$pointer.Time) / $usPerPixel, [MidpointRounding]::AwayFromZero))
        if ($shift -eq 0) { $shift = if ($TimeUs -gt $pointer.Time) { 2 } else { -2 } }
        $target = [Math]::Max($geometry.Left + 2, [Math]::Min($geometry.Right - 2, $target + $shift))
    }
    throw "$Phase window hover did not land on marker #$Number at $TimeUs µs"
}

function Clear-TimelineHover($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$Number, [int64]$TimeUs, [string]$Actor, [string]$Before, [string]$After, [string]$Phase) {
    Move-TimelinePointer $UiRecord $DaemonRecord $Window 10 10
    $title = '\A标记预览 · ' + $TimeUs + ' µs\z'
    $detail = Get-TimelineMarkerDetailPattern $Number $TimeUs $Actor $Before $After
    [void](Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $title "$Phase preview restored after hover" 10)
    [void](Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $detail "$Phase detail restored after hover" 10)
}

function Assert-TimelinePausedCapture([string]$Root, [int64]$MarkerUs, [string]$Before, [string]$After) {
    if (-not (Test-Path -LiteralPath $Root -PathType Container)) { throw "Missing recording root: $Root" }
    $captures = @(Get-ChildItem -LiteralPath $Root -Directory -Filter 'capture-*' -ErrorAction SilentlyContinue)
    if ($captures.Count -ne 1) { throw "Expected one completed capture, found $($captures.Count) under $Root" }
    $capture = $captures[0].FullName
    $segments = @(Get-ChildItem -LiteralPath $capture -Directory -Filter 'capture-*')
    if ($segments.Count -ne 1 -or @(Get-ChildItem -LiteralPath $capture -Force).Count -ne 3) {
        throw 'Expected one recording segment plus pauses.json and counts.json'
    }
    $segment = $segments[0].FullName
    if (@(Get-ChildItem -LiteralPath $segment -Force).Count -ne 3) { throw 'Expected one manifest and two tracks' }
    $manifest = Assert-AdvancedManifest $segment
    $tracks = @()
    for ($index = 0; $index -lt 2; $index++) {
        $trackPath = Join-Path $segment $manifest.Tracks[$index].Path
        $raw = Read-Mf4Track $trackPath $manifest.Tracks[$index].Id
        $times = @()
        for ($row = 0; $row -lt $raw.Samples; $row++) {
            $times += [int64]([Math]::Round([double]$raw.Times[$row] * 1000000.0, [MidpointRounding]::AwayFromZero))
        }
        for ($row = 1; $row -lt $times.Count; $row++) {
            if ($times[$row] -lt $times[$row - 1]) { throw "MF4 $($manifest.Tracks[$index].Id) time moved backwards at row $row" }
        }
        $events = @(Read-Mf4Events $trackPath)
        $tracks += [pscustomobject]@{ Id = $manifest.Tracks[$index].Id; Times = $times; Samples = $raw.Samples; Events = $events }
    }
    $signature = { param($list) (@($list | ForEach-Object { "$($_.TimestampUs)|$($_.EventType)|$($_.Cause)|$($_.Name)|$($_.Comment)" }) -join "`n") }
    if ((& $signature $tracks[0].Events) -cne (& $signature $tracks[1].Events)) { throw 'Paused capture MF4 tracks have different event chains' }
    $events = @($tracks[0].Events)
    if ($events.Count -ne 3 -or $events[0].Name -cne '录制暂停' -or $events[1].Name -cne '3' -or $events[2].Name -cne '录制恢复') {
        throw "Paused capture expected 录制暂停, 3, 录制恢复 events; got $(@($events | ForEach-Object { $_.Name }) -join ',')"
    }
    # MF4 EVBLOCK 的暂停、恢复来自人工操作，中间的标定来自经批准的 MCP。
    $expectedCauses = @(4, 2, 4)
    for ($index = 0; $index -lt $events.Count; $index++) {
        $event = $events[$index]
        if ($event.EventType -ne 6 -or $event.Cause -ne $expectedCauses[$index]) {
            throw "Paused capture event $($event.Name) has type=$($event.EventType), cause=$($event.Cause), expected marker cause=$($expectedCauses[$index])"
        }
    }
    if ($events[0].TimestampUs -ge $MarkerUs -or $MarkerUs -ge $events[2].TimestampUs -or $events[1].TimestampUs -ne $MarkerUs) {
        throw "Paused capture marker time is not in the pause gap: pause=$($events[0].TimestampUs) marker=$MarkerUs event=$($events[1].TimestampUs) resume=$($events[2].TimestampUs)"
    }
    $detailPattern = '\A主通道 · mcp · [^\r\n]+ · 1 项\r?\ncal_kp\[0\]  ' + [regex]::Escape($Before) + ' → ' + [regex]::Escape($After) + '\z'
    if ($events[1].Comment -cnotmatch $detailPattern) { throw "Paused capture marker detail mismatch: $($events[1].Comment)" }
    $pausesPath = Join-Path $capture 'pauses.json'
    try { $pauses = [IO.File]::ReadAllText($pausesPath) | ConvertFrom-Json -ErrorAction Stop }
    catch { throw "Invalid pauses.json: $($_.Exception.Message)" }
    Assert-JsonKeys $pauses @('schema_version', 'channels') 'pauses.json'
    if ([string](JsonField $pauses 'schema_version') -cne '1') { throw 'pauses.json schema_version is not 1' }
    $channels = @(JsonProperty $pauses 'channels')
    if ($channels.Count -ne 2) { throw "pauses.json expected 2 channels, got $($channels.Count)" }
    $resolved = @()
    foreach ($track in $tracks) {
        $matchingChannels = @()
        foreach ($channel in $channels) { if ((JsonField $channel 'id') -ceq $track.Id) { $matchingChannels += $channel } }
        if ($matchingChannels.Count -ne 1) { throw "pauses.json channel mismatch for $($track.Id)" }
        Assert-JsonKeys $matchingChannels[0] @('id', 'pauses') "pauses.json $($track.Id)"
        $intervals = @(JsonProperty $matchingChannels[0] 'pauses')
        if ($intervals.Count -ne 1) { throw "pauses.json expected one interval for $($track.Id), got $($intervals.Count)" }
        Assert-JsonKeys $intervals[0] @('paused_us', 'resumed_us') "pauses.json $($track.Id) interval"
        $resumedText = JsonField $intervals[0] 'resumed_us'
        if ([string]::IsNullOrEmpty($resumedText)) { throw "pauses.json $($track.Id) has an unresolved pause" }
        $pausedUs = [int64](JsonField $intervals[0] 'paused_us')
        $resumedUs = [int64]$resumedText
        if ($pausedUs -ge $resumedUs -or ($resumedUs - $pausedUs) -lt 200000) { throw "pauses.json $($track.Id) did not record a meaningful pause gap: $pausedUs..$resumedUs" }
        if ($MarkerUs -le $pausedUs -or $MarkerUs -ge $resumedUs) { throw "Paused marker $MarkerUs is outside $($track.Id) pause interval $pausedUs..$resumedUs" }
        $pre = @($track.Times | Where-Object { $_ -lt $pausedUs })
        $post = @($track.Times | Where-Object { $_ -ge $pausedUs })
        $middle = @($track.Times | Where-Object { $_ -gt $pausedUs -and $_ -lt $resumedUs })
        if (-not $pre.Count -or -not $post.Count -or $middle.Count -ne 0) { throw "MF4 $($track.Id) did not preserve the paused data gap" }
        $preUs = [int64]$pre[$pre.Count - 1]
        if ([int64]$post[0] -ne $resumedUs) { throw "MF4 $($track.Id) resumed at $($post[0]) but pauses.json says $resumedUs" }
        if (($pausedUs - $preUs) -gt 2000000) { throw "$($track.Id) last pre-pause sample is more than 2 s stale at pause start: $preUs vs $pausedUs" }
        $resolved += [pscustomobject]@{ Id = $track.Id; PreSampleUs = $preUs; PausedUs = $pausedUs; ResumedUs = $resumedUs }
    }
    $countsPath = Join-Path $capture 'counts.json'
    try { $counts = [IO.File]::ReadAllText($countsPath) | ConvertFrom-Json -ErrorAction Stop }
    catch { throw "Invalid counts.json: $($_.Exception.Message)" }
    Assert-JsonKeys $counts @('received', 'paused', 'dropped', 'written') 'counts.json'
    $received = [int64](JsonField $counts 'received')
    $pausedCount = [int64](JsonField $counts 'paused')
    $dropped = [int64](JsonField $counts 'dropped')
    $written = [int64](JsonField $counts 'written')
    $samples = [int64]($tracks[0].Samples + $tracks[1].Samples)
    if ($dropped -ne 0 -or $received -ne ($pausedCount + $written) -or $written -ne $samples) {
        throw "Paused capture counts mismatch: received=$received paused=$pausedCount written=$written samples=$samples dropped=$dropped"
    }
    $flagsResolved = @($resolved | Where-Object { $_.Id -ceq 'xcp:obs_flags' })
    $rpmResolved = @($resolved | Where-Object { $_.Id -ceq 'xcp:obs_rpm' })
    if ($flagsResolved.Count -ne 1 -or $rpmResolved.Count -ne 1) { throw 'Paused capture pause intervals did not match both selected channels' }
    return [pscustomobject]@{
        FlagsPreSampleUs = [int64]$flagsResolved[0].PreSampleUs
        RpmPreSampleUs = [int64]$rpmResolved[0].PreSampleUs
        Received = $received; Paused = $pausedCount; Written = $written
    }
}

function Assert-TimelinePlaybackGapMarker($UiRecord, $DaemonRecord, [IntPtr]$Window, [int]$Number, [int64]$TimeUs, [string]$Before, [string]$After, [int64]$FlagsPreSampleUs, [int64]$RpmPreSampleUs, [string]$Phase) {
    $detail = Get-TimelineMarkerDetailPattern $Number $TimeUs 'mcp' $Before $After
    $nav = '\A标定标记 #' + $Number + ' · ' + $TimeUs + ' µs · 共 1 个\z'
    [void](Wait-UiaTextMatch $UiRecord $DaemonRecord $Window '\AMF4 回放 · 2 路 · Ctrl 拖动 A，Alt 拖动 B\z' "$Phase playback title" 15)
    [void](Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $nav "$Phase navigation title" 15)
    [void](Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $detail "$Phase marker detail" 15)
    $numericPattern = '-?(?:[0-9]+(?:\.[0-9]+)?(?:e[+-]?[0-9]+)?)'
    $flagsPattern = '\Axcp:obs_flags\s+指针 ' + $TimeUs + ' µs\s+缺测 · 末次 ' + $numericPattern + '(?: [^@\r\n]+)? @ (?<time>[0-9]+) µs\s+A —\s+B —\z'
    $rpmPattern = '\Axcp:obs_rpm\s+指针 ' + $TimeUs + ' µs\s+缺测 · 末次 ' + $numericPattern + '(?: [^@\r\n]+)? @ (?<time>[0-9]+) µs\s+A —\s+B —\z'
    $flags = Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $flagsPattern "$Phase flags gap readout" 10
    $rpm = Wait-UiaTextMatch $UiRecord $DaemonRecord $Window $rpmPattern "$Phase rpm gap readout" 10
    if ($flags.Rect.Top -ge $rpm.Rect.Top) { throw "$Phase playback readouts did not keep selected channel order" }
    $flagsTime = [int64]([regex]::Match($flags.Text, $flagsPattern).Groups['time'].Value)
    $rpmTime = [int64]([regex]::Match($rpm.Text, $rpmPattern).Groups['time'].Value)
    if ($flagsTime -ne $FlagsPreSampleUs -or $rpmTime -ne $RpmPreSampleUs) {
        throw "$Phase playback sample times differ from MF4 gap: flags=$flagsTime/$FlagsPreSampleUs rpm=$rpmTime/$RpmPreSampleUs"
    }
    if ($flagsTime -ge $TimeUs -or $rpmTime -ge $TimeUs) {
        throw "$Phase playback gap sample must precede the event: marker=$TimeUs flags=$flagsTime rpm=$rpmTime"
    }
    return [pscustomobject]@{ FlagsText = $flags.Text; RpmText = $rpm.Text; FlagsTime = $flagsTime; RpmTime = $rpmTime }
}

function Invoke-TimelineTool($Session, [string]$CliPath, [string]$Prefix, [string]$Name, [string]$Tool, [hashtable]$Arguments) {
    $approval = Start-ArchiveMcpApproval $Session.Ui $Session.Daemon $Session.Window $CliPath $Prefix $Name $Tool $Arguments
    try {
        $response = Complete-ArchiveMcpApproval $Session.Ui $Session.Daemon $Session.Window $approval
    } finally {
        Stop-ArchiveMcpAttempt $approval
    }
    if ($response.IsError) { throw "Timeline $Tool rejected: $($response.Text)" }
    return ($response.Text | ConvertFrom-Json -ErrorAction Stop)
}

function Invoke-TimelineTextTool($Session, [string]$CliPath, [string]$Prefix, [string]$Name, [string]$Tool, [hashtable]$Arguments) {
    $approval = Start-ArchiveMcpApproval $Session.Ui $Session.Daemon $Session.Window $CliPath $Prefix $Name $Tool $Arguments
    try {
        $response = Complete-ArchiveMcpApproval $Session.Ui $Session.Daemon $Session.Window $approval
    } finally {
        Stop-ArchiveMcpAttempt $approval
    }
    if ($response.IsError) { throw "Timeline $Tool rejected: $($response.Text)" }
    if ([string]::IsNullOrWhiteSpace($response.Text)) { throw "Timeline $Tool returned empty text" }
    return [string]$response.Text
}

function Assert-TimelineAuditUnchanged([string]$AuditPath, [string]$ExpectedHash, [int]$ExpectedCount, [string]$Phase) {
    $entries = @(Read-Audit $AuditPath)
    if ($entries.Count -ne $ExpectedCount) {
        throw "$Phase changed the write audit count: $($entries.Count) entries, expected $ExpectedCount"
    }
    $actual = (Get-FileHash -LiteralPath $AuditPath -Algorithm SHA256).Hash
    if ($actual -cne $ExpectedHash) { throw "$Phase changed the write audit: $ExpectedHash -> $actual" }
}

function Get-New-TimelineCapture([string]$Root, [string[]]$Before, [string]$Phase) {
    $captures = @(Get-ChildItem -LiteralPath $Root -Directory -Filter 'capture-*' -ErrorAction SilentlyContinue |
        Where-Object { $Before -cnotcontains $_.Name })
    if ($captures.Count -ne 1) { throw "$Phase expected one new capture directory, found $($captures.Count)" }
    return $captures[0].FullName
}

function Assert-TimelineMf4Samples([string]$Path, [string]$ExpectedId, [string]$Phase) {
    $track = Read-Mf4Track $Path $ExpectedId
    if ($track.Samples -le 0) { throw "$Phase has no samples for $ExpectedId in $Path" }
    $lastTime = [double]0
    for ($index = 0; $index -lt $track.Samples; $index++) {
        $time = [double]$track.Times[$index]; $value = [double]$track.Values[$index]
        if ([double]::IsNaN($time) -or [double]::IsInfinity($time) -or [double]::IsNaN($value) -or [double]::IsInfinity($value)) {
            throw "$Phase contains a non-finite sample for $ExpectedId at row $index in $Path"
        }
        if ($index -gt 0 -and $time -lt $lastTime) {
            throw "$Phase time moved backwards for $ExpectedId at row $index in $Path"
        }
        $lastTime = $time
    }
    return $track
}

function Assert-TimelineLiveCapture([string]$CaptureDir, [int64]$ExpectedReceived, [int64]$ExpectedPaused, [int64]$ExpectedWritten, [string]$Phase) {
    if (-not (Test-Path -LiteralPath $CaptureDir -PathType Container)) { throw "$Phase missing capture directory $CaptureDir" }
    if (Test-Path -LiteralPath (Join-Path $CaptureDir 'incomplete')) { throw "$Phase retained the incomplete marker" }
    $entries = @(Get-ChildItem -LiteralPath $CaptureDir -Force)
    $segments = @(Get-ChildItem -LiteralPath $CaptureDir -Directory -Filter 'capture-*' -ErrorAction SilentlyContinue)
    $names = @($entries | ForEach-Object { $_.Name })
    if ($entries.Count -ne 3 -or $segments.Count -ne 1 -or $names -cnotcontains 'pauses.json' -or $names -cnotcontains 'counts.json') {
        throw "$Phase expected one segment, pauses.json and counts.json; found $($names -join ',')"
    }
    $countsPath = Join-Path $CaptureDir 'counts.json'
    try { $counts = [IO.File]::ReadAllText($countsPath) | ConvertFrom-Json -ErrorAction Stop }
    catch { throw "$Phase invalid counts.json: $($_.Exception.Message)" }
    Assert-JsonKeys $counts @('received', 'paused', 'dropped', 'written') "$Phase counts.json"
    $received = [int64](JsonField $counts 'received')
    $paused = [int64](JsonField $counts 'paused')
    $dropped = [int64](JsonField $counts 'dropped')
    $written = [int64](JsonField $counts 'written')
    if ($received -ne $ExpectedReceived -or $paused -ne $ExpectedPaused -or $written -ne $ExpectedWritten) {
        throw "$Phase counts mismatch: received=$received/$ExpectedReceived paused=$paused/$ExpectedPaused written=$written/$ExpectedWritten"
    }
    if ($dropped -ne 0 -or $written -le 0 -or $paused -le 0 -or $received -ne ($paused + $written)) {
        throw "$Phase invalid sample accounting: received=$received paused=$paused written=$written dropped=$dropped"
    }
    $manifest = Assert-AdvancedManifest $segments[0].FullName
    $tracks = @()
    for ($index = 0; $index -lt 2; $index++) {
        $track = Assert-TimelineMf4Samples (Join-Path $segments[0].FullName $manifest.Tracks[$index].Path) $manifest.Tracks[$index].Id $Phase
        $tracks += [pscustomobject]@{ Id = $manifest.Tracks[$index].Id; Track = $track }
    }
    $samples = [int64]($tracks[0].Track.Samples + $tracks[1].Track.Samples)
    if ($samples -ne $written) { throw "$Phase MF4 sample total $samples differs from written $written" }
    $pausesPath = Join-Path $CaptureDir 'pauses.json'
    try { $pauses = [IO.File]::ReadAllText($pausesPath) | ConvertFrom-Json -ErrorAction Stop }
    catch { throw "$Phase invalid pauses.json: $($_.Exception.Message)" }
    Assert-JsonKeys $pauses @('schema_version', 'channels') "$Phase pauses.json"
    if ((JsonField $pauses 'schema_version') -cne '1') { throw "$Phase pauses.json schema_version is not 1" }
    $channels = @(JsonProperty $pauses 'channels')
    if ($channels.Count -ne 2) { throw "$Phase pauses.json expected 2 channels, got $($channels.Count)" }
    foreach ($item in $tracks) {
        $matching = @($channels | Where-Object { (JsonField $_ 'id') -ceq $item.Id })
        if ($matching.Count -ne 1) { throw "$Phase pauses.json channel mismatch for $($item.Id)" }
        Assert-JsonKeys $matching[0] @('id', 'pauses') "$Phase pauses.json $($item.Id)"
        $intervals = @(JsonProperty $matching[0] 'pauses')
        if ($intervals.Count -ne 1) { throw "$Phase pauses.json expected one interval for $($item.Id), got $($intervals.Count)" }
        Assert-JsonKeys $intervals[0] @('paused_us', 'resumed_us') "$Phase pauses.json $($item.Id) interval"
        if ([string]::IsNullOrEmpty((JsonField $intervals[0] 'resumed_us'))) { throw "$Phase pauses.json has an unresolved pause for $($item.Id)" }
        $pausedUs = [int64](JsonField $intervals[0] 'paused_us')
        $resumedUs = [int64](JsonField $intervals[0] 'resumed_us')
        if ($pausedUs -ge $resumedUs -or ($resumedUs - $pausedUs) -lt 100000) {
            throw "$Phase pauses.json interval did not record a meaningful pause gap for $($item.Id): $pausedUs..$resumedUs"
        }
        $times = @()
        for ($row = 0; $row -lt $item.Track.Samples; $row++) {
            $times += [int64]([Math]::Round([double]$item.Track.Times[$row] * 1000000.0, [MidpointRounding]::AwayFromZero))
        }
        $pre = @($times | Where-Object { $_ -lt $pausedUs })
        $post = @($times | Where-Object { $_ -ge $resumedUs })
        $middle = @($times | Where-Object { $_ -gt $pausedUs -and $_ -lt $resumedUs })
        if (-not $pre.Count -or -not $post.Count -or $middle.Count -ne 0) {
            throw "$Phase MF4 $($item.Id) did not preserve pre-pause, paused gap and resumed samples"
        }
        if ([int64]$post[0] -ne $resumedUs) {
            throw "$Phase MF4 $($item.Id) resumed at $($post[0]) but pauses.json says $resumedUs"
        }
    }
    return [pscustomobject]@{ Samples = $samples; Paused = $paused; Written = $written }
}

function Assert-TimelineMultiTrackCapture([string]$CaptureDir, [string]$Phase) {
    if (-not (Test-Path -LiteralPath $CaptureDir -PathType Container)) { throw "$Phase missing capture directory $CaptureDir" }
    $files = @(Get-ChildItem -LiteralPath $CaptureDir -Force)
    $names = @($files | ForEach-Object { $_.Name })
    if ($files.Count -ne 3 -or $names -cnotcontains 'manifest.json' -or $names -cnotcontains 'track-0.mf4' -or $names -cnotcontains 'track-1.mf4') {
        throw "$Phase expected manifest.json, track-0.mf4 and track-1.mf4; found $($names -join ',')"
    }
    $manifest = Assert-AdvancedManifest $CaptureDir
    $flags = Assert-AdvancedMf4 (Join-Path $CaptureDir $manifest.Tracks[0].Path) $manifest.Tracks[0].Id 100.0 1000.0
    $rpm = Assert-AdvancedMf4 (Join-Path $CaptureDir $manifest.Tracks[1].Path) $manifest.Tracks[1].Id 800.0 6000.0
    return [pscustomobject]@{ Samples = [int64]($flags.Samples + $rpm.Samples); Flags = $flags; Rpm = $rpm }
}

function Assert-TimelineWindowCapture([string]$CaptureDir, [string]$ExpectedId, [double]$MinimumValue, [double]$MaximumValue, [string]$Phase) {
    if (-not (Test-Path -LiteralPath $CaptureDir -PathType Container)) { throw "$Phase missing capture directory $CaptureDir" }
    $files = @(Get-ChildItem -LiteralPath $CaptureDir -Force)
    if ($files.Count -ne 1 -or $files[0].Name -cne 'window.mf4') {
        throw "$Phase expected only window.mf4, found $(@($files | ForEach-Object { $_.Name }) -join ',')"
    }
    return (Assert-AdvancedMf4 (Join-Path $CaptureDir 'window.mf4') $ExpectedId $MinimumValue $MaximumValue)
}

function Assert-TimelineDaqFrame($Frame, [string]$Phase) {
    Assert-JsonKeys $Frame @('kind', 'timestamp_us', 'pid', 'bytes') $Phase
    if ((JsonField $Frame 'kind') -cne 'daq') { throw "$Phase frame kind is not daq" }
    Assert-JsonInteger (JsonProperty $Frame 'timestamp_us') "$Phase timestamp_us" 0
    Assert-JsonInteger (JsonProperty $Frame 'pid') "$Phase pid" 0
    Assert-JsonInteger (JsonProperty $Frame 'bytes') "$Phase payload length" 1
}

function Assert-TimelineStreamEnvelope($Envelope, [string]$Capability, [string]$Phase) {
    Assert-JsonKeys $Envelope @('schema_version', 'capability', 'truncated', 'redacted', 'data') "$Phase envelope"
    if ((JsonField $Envelope 'schema_version') -cne '1') { throw "$Phase schema_version is not 1" }
    if ((JsonField $Envelope 'capability') -cne $Capability) { throw "$Phase capability mismatch" }
    $truncated = JsonProperty $Envelope 'truncated'; $redacted = JsonProperty $Envelope 'redacted'
    if ($truncated -isnot [bool] -or $truncated) { throw "$Phase marked the stream truncated" }
    if ($redacted -isnot [bool] -or $redacted) { throw "$Phase marked the stream redacted" }
    $data = JsonProperty $Envelope 'data'
    Assert-JsonKeys $data @('end', 'frames') "$Phase data"
    $end = JsonField $data 'end'
    if (@('limit', 'deadline', 'eof') -cnotcontains $end) { throw "$Phase returned an unexpected stream end: $end" }
    $frames = @(JsonProperty $data 'frames')
    if ($frames.Count -lt 1 -or $frames.Count -gt 8) { throw "$Phase returned $($frames.Count) frames, expected 1..8" }
    if ($end -ceq 'limit' -and $frames.Count -ne 8) { throw "$Phase reached limit with $($frames.Count) frames, expected 8" }
    if (($Envelope | ConvertTo-Json -Depth 16 -Compress) -match 'payload|instance_id') {
        throw "$Phase leaked payload or instance_id"
    }
    return $frames
}

function Verify-Timeline([string]$UiPath, [string]$CliPath, [string]$Prefix) {
    $timelineState = "$Prefix.timeline-state"
    if (Test-Path -LiteralPath $timelineState) { throw "VerifyTimeline state directory already exists: $timelineState" }
    [void](New-Item -ItemType Directory -Path $timelineState)
    $auditPath = Join-Path $timelineState 'write-audit.jsonl'
    $recordingRoot = Join-Path $timelineState 'recordings'
    $previousRecordings = [Environment]::GetEnvironmentVariable('OPENAPE_RECORDINGS', 'Process')
    [SmokeWindow]::DpiAware()
    $timeline = $null
    try {
        [Environment]::SetEnvironmentVariable('OPENAPE_RECORDINGS', $recordingRoot, 'Process')
        $timeline = Start-VerifiedUi 'VerifyTimeline demo' $UiPath ('--demo --state-dir "{0}"' -f $timelineState) "$Prefix.timeline"
    } finally {
        [Environment]::SetEnvironmentVariable('OPENAPE_RECORDINGS', $previousRecordings, 'Process')
    }
    try {
        Assert-EditorWindow $timeline.Ui $timeline.Daemon $timeline.Window
        $deadline = [DateTime]::UtcNow.AddSeconds(20); $frames = [int64]0
        do {
            $progress = Get-AdvancedMetrics $CliPath $timeline.Port 'VerifyTimeline warmup'
            $frames = $progress.Frames
            if ($frames -ge 300) { break }
            Assert-EditorWindow $timeline.Ui $timeline.Daemon $timeline.Window
            Start-Sleep -Milliseconds 150
        } while ([DateTime]::UtcNow -lt $deadline)
        if ($frames -lt 300) { throw "VerifyTimeline demo produced only $frames DAQ frames during warmup" }

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window 'xcp:obs_flags'
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window 'xcp:obs_rpm'
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '已选 2 路')
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '标定页'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '筛选标定量')
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '观测'
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '已选 2 路')
        Log -Level PASS -Message 'VerifyTimeline kept two selected channels while switching observation and calibration pages'

        $check = Invoke-TimelineTool $timeline $CliPath $Prefix 'config-invalid' 'adapter_config_check' @{toml='schema_version = "PRIVATE_SENTINEL"'}
        if ($check.capability -ne 'adapter.config_check' -or $check.data.valid -ne $false -or
            ($check | ConvertTo-Json -Depth 8) -match 'PRIVATE_SENTINEL') { throw 'Invalid configuration check mismatch' }
        $beforePage = Invoke-TimelineTool $timeline $CliPath $Prefix 'page-before' 'calibration_page_get' @{}
        $diff = Invoke-TimelineTool $timeline $CliPath $Prefix 'page-diff' 'calibration_page_diff' @{reference=0;working=1}
        $afterPage = Invoke-TimelineTool $timeline $CliPath $Prefix 'page-after' 'calibration_page_get' @{}
        if ($diff.kind -ne 'calibration_page_diff' -or $diff.read_only -ne $false -or
            $diff.data.reference_page -ne 0 -or $diff.data.working_page -ne 1 -or
            $beforePage.data.page -ne 0 -or $afterPage.data.page -ne $beforePage.data.page) { throw 'Calibration page restore mismatch' }
        $raw = Invoke-TimelineTool $timeline $CliPath $Prefix 'read-kp' 'memory_read' @{address='0x2090';len=4}
        if ($raw.capability -ne 'memory.read' -or $raw.data.address -ne '0x00002090' -or
            $raw.data.len -ne 4 -or $raw.data.data_hex -ne '0000c03f') { throw 'Unexpected cal_kp memory read' }
        if (@(Read-Audit $auditPath).Count -ne 0) { throw 'Unexpected calibration write before timeline commits' }
        Log -Level PASS -Message 'Configuration rejection redacted, calibration page restored, raw cal_kp verified without writes'

        $firstUs = Invoke-TimelineApprovedWrite $timeline.Ui $timeline.Daemon $timeline.Window $CliPath $Prefix 'write-1' 'cal_kp' 1.5 2.5 '0000c03f' '00002040' $auditPath 'ai:mcp@*' 1
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '标定 #1 已回读' 12)
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 1 个 · 可前后跳转预览\z' 'one marker after first commit' 10)
        Log -Level PASS -Message "VerifyTimeline recorded first commit as marker #1 at $firstUs µs"

        $secondUs = Invoke-TimelineApprovedWrite $timeline.Ui $timeline.Daemon $timeline.Window $CliPath $Prefix 'write-2' 'cal_kp' 2.5 3.5 '00002040' '00006040' $auditPath 'ai:mcp@*' 2
        if ($secondUs -le $firstUs) { throw "VerifyTimeline marker time did not advance: $firstUs -> $secondUs" }
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '标定 #2 已回读' 12)
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 2 个 · 可前后跳转预览\z' 'two markers after second commit' 10)
        Log -Level PASS -Message "VerifyTimeline recorded separate second commit as marker #2 at $secondUs µs"

        $auditBeforeNavigation = (Get-FileHash -LiteralPath $auditPath -Algorithm SHA256).Hash
        $framesBeforeNavigation = (Get-AdvancedMetrics $CliPath $timeline.Port 'VerifyTimeline before navigation').Frames
        Wait-UiaEnabledState $timeline.Ui $timeline.Daemon $timeline.Window '上一标记' $true | Out-Null
        Wait-UiaEnabledState $timeline.Ui $timeline.Daemon $timeline.Window '下一标记' $true | Out-Null
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '下一标记'
        $first = Assert-TimelineMarkerPreview $timeline.Ui $timeline.Daemon $timeline.Window 1 $firstUs 'mcp' '1.5' '2.5' 'marker #1'
        Wait-UiaEnabledState $timeline.Ui $timeline.Daemon $timeline.Window '上一标记' $false | Out-Null
        Wait-UiaEnabledState $timeline.Ui $timeline.Daemon $timeline.Window '下一标记' $true | Out-Null
        Capture-AdvancedWindow $timeline.Ui $timeline.Daemon $timeline.Window "$Prefix.timeline-marker1.png"

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '暂停预览'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '恢复预览')
        $hover1 = Find-TimelineMarkerHover $timeline.Ui $timeline.Daemon $timeline.Window 1 $firstUs 'mcp' '1.5' '2.5' 'marker #1 hover'
        [void](Wait-UiaTextAbsent $timeline.Ui $timeline.Daemon $timeline.Window '\A标记预览 · [0-9]+ µs\z' 'preview bar replaced by window hover #1')
        $hoverRead1 = Wait-TimelineHoverReadout $timeline.Ui $timeline.Daemon $timeline.Window 1 $firstUs 'mcp' '1.5' '2.5' 'marker #1 window hover'
        Capture-AdvancedWindow $timeline.Ui $timeline.Daemon $timeline.Window "$Prefix.timeline-hover1.png"
        Clear-TimelineHover $timeline.Ui $timeline.Daemon $timeline.Window 1 $firstUs 'mcp' '1.5' '2.5' 'marker #1 hover'

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '下一标记'
        $second = Assert-TimelineMarkerPreview $timeline.Ui $timeline.Daemon $timeline.Window 2 $secondUs 'mcp' '2.5' '3.5' 'marker #2'
        if ($second.FlagsTime -le $first.FlagsTime -or $second.RpmTime -le $first.RpmTime) {
            throw "VerifyTimeline marker readouts did not advance with event time: #1=$($first.FlagsTime)/$($first.RpmTime) #2=$($second.FlagsTime)/$($second.RpmTime)"
        }
        Wait-UiaEnabledState $timeline.Ui $timeline.Daemon $timeline.Window '下一标记' $false | Out-Null
        Wait-UiaEnabledState $timeline.Ui $timeline.Daemon $timeline.Window '上一标记' $true | Out-Null
        Capture-AdvancedWindow $timeline.Ui $timeline.Daemon $timeline.Window "$Prefix.timeline-marker2.png"

        $hover2 = Find-TimelineMarkerHover $timeline.Ui $timeline.Daemon $timeline.Window 2 $secondUs 'mcp' '2.5' '3.5' 'marker #2 hover'
        [void](Wait-UiaTextAbsent $timeline.Ui $timeline.Daemon $timeline.Window '\A标记预览 · [0-9]+ µs\z' 'preview bar replaced by window hover #2')
        $hoverRead2 = Wait-TimelineHoverReadout $timeline.Ui $timeline.Daemon $timeline.Window 2 $secondUs 'mcp' '2.5' '3.5' 'marker #2 window hover'
        Capture-AdvancedWindow $timeline.Ui $timeline.Daemon $timeline.Window "$Prefix.timeline-hover2.png"
        Clear-TimelineHover $timeline.Ui $timeline.Daemon $timeline.Window 2 $secondUs 'mcp' '2.5' '3.5' 'marker #2 hover'
        Log -Level PASS -Message "VerifyTimeline window-message hover matched markers #1 ($($hoverRead1.Time) µs) and #2 ($($hoverRead2.Time) µs) with event details and channel readouts while preview was frozen"
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '恢复预览'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '暂停预览')
        Log -Level PASS -Message 'VerifyTimeline navigated next through #1 then #2 and checked channel, time, cell and before/after values'

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '上一标记'
        $firstAgain = Assert-TimelineMarkerPreview $timeline.Ui $timeline.Daemon $timeline.Window 1 $firstUs 'mcp' '1.5' '2.5' 'marker #1 reversed'
        if ($firstAgain.FlagsTime -ne $first.FlagsTime -or $firstAgain.RpmTime -ne $first.RpmTime -or
            $firstAgain.FlagsText -cne $first.FlagsText -or $firstAgain.RpmText -cne $first.RpmText) {
            throw 'VerifyTimeline previous-marker readout differed from the first visit'
        }
        Log -Level PASS -Message 'VerifyTimeline previous navigation restored identical event-time readouts'

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '暂停预览'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '恢复预览')
        $pausedBefore = (Get-AdvancedMetrics $CliPath $timeline.Port 'VerifyTimeline preview paused').Frames
        Start-Sleep -Milliseconds 700
        $pausedAfter = (Get-AdvancedMetrics $CliPath $timeline.Port 'VerifyTimeline preview paused later').Frames
        if ($pausedAfter -le $pausedBefore + 10) {
            throw "VerifyTimeline preview pause stopped DAQ reception: $pausedBefore -> $pausedAfter"
        }
        $pausedFirst = Assert-TimelineMarkerPreview $timeline.Ui $timeline.Daemon $timeline.Window 1 $firstUs 'mcp' '1.5' '2.5' 'marker #1 paused'
        if ($pausedFirst.FlagsText -cne $first.FlagsText -or $pausedFirst.RpmText -cne $first.RpmText) {
            throw 'VerifyTimeline preview pause changed the frozen event-time readout'
        }
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '下一标记'
        $pausedSecond = Assert-TimelineMarkerPreview $timeline.Ui $timeline.Daemon $timeline.Window 2 $secondUs 'mcp' '2.5' '3.5' 'marker #2 paused'
        if ($pausedSecond.FlagsText -cne $second.FlagsText -or $pausedSecond.RpmText -cne $second.RpmText) {
            throw 'VerifyTimeline preview pause changed marker #2 readout'
        }
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '上一标记'
        [void](Assert-TimelineMarkerPreview $timeline.Ui $timeline.Daemon $timeline.Window 1 $firstUs 'mcp' '1.5' '2.5' 'marker #1 paused return')
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '恢复预览'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '暂停预览')
        Log -Level PASS -Message "VerifyTimeline kept marker jumps usable while preview paused; DAQ advanced $pausedBefore->$pausedAfter"

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '取消预览'
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 2 个 · 可前后跳转预览\z' 'marker controls after cancel' 10)
        [void](Wait-UiaTextAbsent $timeline.Ui $timeline.Daemon $timeline.Window '\A标记预览 · [0-9]+ µs\z' 'marker preview after cancel')
        [void](Wait-UiaTextAbsent $timeline.Ui $timeline.Daemon $timeline.Window '\A事件 #[0-9]+ · [0-9]+ µs · 主通道 ·' 'marker detail after cancel')
        Capture-AdvancedWindow $timeline.Ui $timeline.Daemon $timeline.Window "$Prefix.timeline-cancel.png"

        if ((Get-FileHash -LiteralPath $auditPath -Algorithm SHA256).Hash -ne $auditBeforeNavigation) {
            throw 'VerifyTimeline marker navigation changed the write audit'
        }
        $framesAfterNavigation = (Get-AdvancedMetrics $CliPath $timeline.Port 'VerifyTimeline after navigation').Frames
        if ($framesAfterNavigation -le $framesBeforeNavigation + 10) {
            throw "VerifyTimeline marker navigation stopped DAQ reception: $framesBeforeNavigation -> $framesAfterNavigation"
        }
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '已选 2 路')
        Log -Level PASS -Message "VerifyTimeline navigation, pause and cancel changed no write audit; DAQ advanced $framesBeforeNavigation->$framesAfterNavigation; screenshots are under $Prefix.timeline-*.png"

        $framesBeforeRecording = (Get-AdvancedMetrics $CliPath $timeline.Port 'VerifyTimeline before recording').Frames
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '开始录制'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '停止录制')
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '暂停录制')
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '录制中')
        $recordingFrames = Wait-TimelineFramesAdvance $CliPath $timeline.Port $framesBeforeRecording 20 'VerifyTimeline unpaused recording'

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '暂停录制'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '继续录制')
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '录制已暂停，仍在接收')
        $pausedFrames = Wait-TimelineFramesAdvance $CliPath $timeline.Port $recordingFrames 20 'VerifyTimeline paused recording reception'

        $thirdUs = Invoke-TimelineApprovedWrite $timeline.Ui $timeline.Daemon $timeline.Window $CliPath $Prefix 'write-3' 'cal_kp' 3.5 4.5 '00006040' '00009040' $auditPath 'ai:mcp@*' 3
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '标定 #3 已回读' 12)
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 3 个 · 可前后跳转预览\z' 'three markers while recording paused' 10)
        $pausedFramesAfterMarker = Wait-TimelineFramesAdvance $CliPath $timeline.Port $pausedFrames 10 'VerifyTimeline paused after marker'

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '继续录制'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '暂停录制')
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '录制中')
        $resumedFrames = Wait-TimelineFramesAdvance $CliPath $timeline.Port $pausedFramesAfterMarker 20 'VerifyTimeline resumed recording'

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '停止录制'
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A末段回放 · 接收 [0-9]+ 写入 [0-9]+ 暂停 [0-9]+ 丢弃 0 · .+\z' 'recorded segment finished and reopened' 30)
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '返回实时  F6')
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 1 个 · 可前后跳转预览\z' 'replayed recording exposes marker #3' 15)
        $capture = Assert-TimelinePausedCapture $recordingRoot $thirdUs '3.5' '4.5'
        Wait-UiaEnabledState $timeline.Ui $timeline.Daemon $timeline.Window '下一标记' $true | Out-Null
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '下一标记'
        $replayed = Assert-TimelinePlaybackGapMarker $timeline.Ui $timeline.Daemon $timeline.Window 3 $thirdUs '3.5' '4.5' $capture.FlagsPreSampleUs $capture.RpmPreSampleUs 'automatic MF4 reopen'
        $recordingReplayPath = "$Prefix.timeline-recording-replay.png"
        Capture-AdvancedWindow $timeline.Ui $timeline.Daemon $timeline.Window $recordingReplayPath
        [void](Assert-CurvePalette $recordingReplayPath @(0, 1) 'VerifyTimeline paused MF4 replay')
        Log -Level PASS -Message "VerifyTimeline paused recording kept event #3 at $thirdUs µs inside the MF4 gap; counts received=$($capture.Received) paused=$($capture.Paused) written=$($capture.Written); playback samples requested $($replayed.FlagsTime)/$($replayed.RpmTime)"

        $auditAfterRecording = (Get-FileHash -LiteralPath $auditPath -Algorithm SHA256).Hash
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '取消预览'
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '返回实时  F6'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '录制窗口  F6')
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 3 个 · 可前后跳转预览\z' 'live markers restored after playback' 15)
        Wait-UiaEnabledState $timeline.Ui $timeline.Daemon $timeline.Window '刷新' $true | Out-Null
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '刷新'
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A共 1 项录制 · 可打开末段或按分段重开\z' 'recording list refreshed' 15)
        if ($null -eq (Find-UiaElement $timeline.Window '分段 1')) {
            Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '录制列表'
        }
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '分段 1')
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '分段 1'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '单段重开')
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '单段重开'
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '单段回放 · 2 路' 20)
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 1 个 · 可前后跳转预览\z' 'explicit single segment reopen exposes marker #3' 15)
        Wait-UiaEnabledState $timeline.Ui $timeline.Daemon $timeline.Window '下一标记' $true | Out-Null
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '下一标记'
        [void](Assert-TimelinePlaybackGapMarker $timeline.Ui $timeline.Daemon $timeline.Window 3 $thirdUs '3.5' '4.5' $capture.FlagsPreSampleUs $capture.RpmPreSampleUs 'explicit MF4 segment reopen')
        if ((Get-FileHash -LiteralPath $auditPath -Algorithm SHA256).Hash -ne $auditAfterRecording) {
            throw 'VerifyTimeline playback navigation changed the write audit'
        }
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '取消预览'
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '返回实时  F6'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '录制窗口  F6')
        Log -Level PASS -Message "VerifyTimeline explicitly reopened the paused MF4 segment; marker #3 and both gap samples aligned to disk; audit unchanged; screenshot $recordingReplayPath"
        $changes = @(
            @{symbol='cal_kp';shape=@();expected=@(4.5);values=@(2.5)},
            @{symbol='cal_axis_x';shape=@(3);expected=@(0,0.5,1);values=@(0.25,0.75,1.25)}
        )
        $approval = Start-ArchiveMcpApproval $timeline.Ui $timeline.Daemon $timeline.Window $CliPath $Prefix 'batch' 'calibration_batch_write' @{changes=$changes}
        try {
            $response = Complete-ArchiveMcpApproval $timeline.Ui $timeline.Daemon $timeline.Window $approval
        } finally {
            Stop-ArchiveMcpAttempt $approval
        }
        if ($response.IsError) { throw "Timeline batch failed: $($response.Text)" }
        $batchUs = Get-TimelineReadbackTime $response.Text 'batch'
        if ($batchUs -le $thirdUs) { throw 'Batch readback timestamp did not advance' }
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '标定 #4 已回读' 12)
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 4 个 · 可前后跳转预览\z' 'one additional event for entire batch' 10)
        $entries = @(Read-Audit $auditPath)
        if ($entries.Count -ne 5 -or $entries[3].symbol -ne 'cal_kp' -or $entries[4].symbol -ne 'cal_axis_x' -or
            $entries[3].actor -notlike 'ai:mcp@*' -or $entries[4].actor -ne $entries[3].actor -or
            -not $entries[3].transaction -or $entries[4].transaction -ne $entries[3].transaction) { throw 'Mixed batch audit mismatch' }
        Log -Level PASS -Message "Two authorized items generated one event #4 at $batchUs µs and two audit entries"

        $auditBeforeRecordingMcp = (Get-FileHash -LiteralPath $auditPath -Algorithm SHA256).Hash
        Assert-TimelineAuditUnchanged $auditPath $auditBeforeRecordingMcp 5 'VerifyTimeline recording MCP baseline'

        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '收起列表')
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '打开末段')
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '单段重开')
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '已选 2 路')
        $playbackOpenText = Invoke-TimelineTextTool $timeline $CliPath $Prefix 'mcp-playback-open' 'recording_playback_open' @{}
        if ($playbackOpenText -cne '已重开录制 · 2 路') { throw "Unexpected recording_playback_open receipt: $playbackOpenText" }
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '单段回放 · 2 路' 20)
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\AMF4 回放 · 2 路 · Ctrl 拖动 A，Alt 拖动 B\z' 'MCP playback open title' 20)
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 1 个 · 可前后跳转预览\z' 'MCP playback open exposes marker #3' 15)
        Wait-UiaEnabledState $timeline.Ui $timeline.Daemon $timeline.Window '下一标记' $true | Out-Null
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '下一标记'
        [void](Assert-TimelinePlaybackGapMarker $timeline.Ui $timeline.Daemon $timeline.Window 3 $thirdUs '3.5' '4.5' $capture.FlagsPreSampleUs $capture.RpmPreSampleUs 'MCP playback open')
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '取消预览'
        Assert-TimelineAuditUnchanged $auditPath $auditBeforeRecordingMcp 5 'recording_playback_open'
        Log -Level PASS -Message 'VerifyTimeline recording_playback_open reopened the selected expanded recording last segment with marker #3 gap samples'

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '返回实时  F6'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '录制窗口  F6')
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 4 个 · 可前后跳转预览\z' 'live markers after MCP playback open' 15)
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '已选 2 路')

        $capturesBeforeMcpLive = @(Get-ChildItem -LiteralPath $recordingRoot -Directory -Filter 'capture-*' |
            ForEach-Object { $_.Name })
        $liveStartText = Invoke-TimelineTextTool $timeline $CliPath $Prefix 'mcp-live-start' 'recording_live_continuous' @{operation='start'}
        if ($liveStartText -cne '已启动连续录制') { throw "Unexpected recording_live_continuous start receipt: $liveStartText" }
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '停止录制')
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '暂停录制')
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '录制中 · 2 路')
        $liveStartFrames = (Get-AdvancedMetrics $CliPath $timeline.Port 'VerifyTimeline MCP live start').Frames
        [void](Wait-TimelineFramesAdvance $CliPath $timeline.Port $liveStartFrames 20 'VerifyTimeline MCP live start reception')

        $livePauseText = Invoke-TimelineTextTool $timeline $CliPath $Prefix 'mcp-live-pause' 'recording_live_continuous' @{operation='pause'}
        if ($livePauseText -cne '录制已暂停，仍在接收') { throw "Unexpected recording_live_continuous pause receipt: $livePauseText" }
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '继续录制')
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '录制已暂停，仍在接收')
        $livePausedFrames = (Get-AdvancedMetrics $CliPath $timeline.Port 'VerifyTimeline MCP live pause').Frames
        [void](Wait-TimelineFramesAdvance $CliPath $timeline.Port $livePausedFrames 20 'VerifyTimeline MCP live pause reception')

        $liveResumeText = Invoke-TimelineTextTool $timeline $CliPath $Prefix 'mcp-live-resume' 'recording_live_continuous' @{operation='resume'}
        if ($liveResumeText -cne '录制中') { throw "Unexpected recording_live_continuous resume receipt: $liveResumeText" }
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '暂停录制')
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A录制中\z' 'MCP live resume status' 8)
        $liveResumedFrames = (Get-AdvancedMetrics $CliPath $timeline.Port 'VerifyTimeline MCP live resume').Frames
        [void](Wait-TimelineFramesAdvance $CliPath $timeline.Port $liveResumedFrames 20 'VerifyTimeline MCP live resume reception')

        $liveStopText = Invoke-TimelineTextTool $timeline $CliPath $Prefix 'mcp-live-stop' 'recording_live_continuous' @{operation='stop'}
        $liveStopMatch = [regex]::Match($liveStopText, '\A已结束录制 · 接收 (?<received>[0-9]+) 写入 (?<written>[0-9]+) 暂停 (?<paused>[0-9]+) 丢弃 (?<dropped>[0-9]+)\z')
        if (-not $liveStopMatch.Success) { throw "Unexpected recording_live_continuous stop receipt: $liveStopText" }
        $liveReceived = [int64]$liveStopMatch.Groups['received'].Value
        $liveWritten = [int64]$liveStopMatch.Groups['written'].Value
        $livePaused = [int64]$liveStopMatch.Groups['paused'].Value
        $liveDropped = [int64]$liveStopMatch.Groups['dropped'].Value
        if ($liveReceived -le 0 -or $liveWritten -le 0 -or $livePaused -le 0 -or $liveDropped -ne 0 -or
            $liveReceived -ne ($liveWritten + $livePaused + $liveDropped)) {
            throw "Invalid recording_live_continuous stop counts: $liveStopText"
        }
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window ("末段回放 · 接收 $liveReceived 写入 $liveWritten 暂停 $livePaused 丢弃 0 ·") 30)
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '返回实时  F6')
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\AMF4 回放 · 2 路 · Ctrl 拖动 A，Alt 拖动 B\z' 'MCP live stop playback title' 15)
        $liveCaptureDir = Get-New-TimelineCapture $recordingRoot $capturesBeforeMcpLive 'recording_live_continuous'
        $liveCapture = Assert-TimelineLiveCapture $liveCaptureDir $liveReceived $livePaused $liveWritten 'VerifyTimeline MCP live capture'
        Assert-TimelineAuditUnchanged $auditPath $auditBeforeRecordingMcp 5 'recording_live_continuous'
        Log -Level PASS -Message "VerifyTimeline recording_live_continuous start/pause/resume/stop wrote $($liveCapture.Samples) samples with $($liveCapture.Paused) paused and zero dropped; audit unchanged"

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '返回实时  F6'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '录制窗口  F6')
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 4 个 · 可前后跳转预览\z' 'live markers after MCP live recording' 15)
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '已选 2 路')

        $capturesBeforeMulti = @(Get-ChildItem -LiteralPath $recordingRoot -Directory -Filter 'capture-*' |
            ForEach-Object { $_.Name })
        $multiText = Invoke-TimelineTextTool $timeline $CliPath $Prefix 'mcp-multi-track' 'recording_multi_track' @{}
        if ($multiText -cne '已保存并重开 2 路') { throw "Unexpected recording_multi_track receipt: $multiText" }
        $multiNotice = Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A已重开 (?<points>[0-9]+) 点 · .+\z' 'MCP multi-track reopened notice' 20
        $multiPoints = [int64]([regex]::Match($multiNotice.Text, '\A已重开 (?<points>[0-9]+) 点 · .+\z').Groups['points'].Value)
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\AMF4 回放 · 2 路 · Ctrl 拖动 A，Alt 拖动 B\z' 'MCP multi-track playback title' 20)
        $multiCaptureDir = Get-New-TimelineCapture $recordingRoot $capturesBeforeMulti 'recording_multi_track'
        $multiCapture = Assert-TimelineMultiTrackCapture $multiCaptureDir 'VerifyTimeline MCP multi-track capture'
        if ($multiPoints -ne $multiCapture.Samples) { throw "MCP multi-track UI points $multiPoints differ from MF4 samples $($multiCapture.Samples)" }
        Assert-TimelineAuditUnchanged $auditPath $auditBeforeRecordingMcp 5 'recording_multi_track'
        Log -Level PASS -Message "VerifyTimeline recording_multi_track saved and reopened $($multiCapture.Samples) samples across two tracks; audit unchanged"

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '返回实时  F6'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '录制窗口  F6')
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 4 个 · 可前后跳转预览\z' 'live markers after MCP multi-track save' 15)
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '已选 2 路')
        # 先用唯一“清空”按钮归零再选回一路，避免同名信号命中表格或曲线卡片的不确定性。
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '清空'
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '已选 0 路')
        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window 'xcp:obs_flags'
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '已选 1 路')
        $singleWindowFrames = (Get-AdvancedMetrics $CliPath $timeline.Port 'VerifyTimeline before MCP single window').Frames
        [void](Wait-TimelineFramesAdvance $CliPath $timeline.Port $singleWindowFrames 30 'VerifyTimeline MCP single window samples')

        $capturesBeforeWindow = @(Get-ChildItem -LiteralPath $recordingRoot -Directory -Filter 'capture-*' |
            ForEach-Object { $_.Name })
        $windowText = Invoke-TimelineTextTool $timeline $CliPath $Prefix 'mcp-save-window' 'recording_save_window' @{}
        if ($windowText -cne '已保存并重开 1 路') { throw "Unexpected recording_save_window receipt: $windowText" }
        $windowNotice = Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A已重开 (?<points>[0-9]+) 点 · .+\z' 'MCP single window reopened notice' 20
        $windowPoints = [int64]([regex]::Match($windowNotice.Text, '\A已重开 (?<points>[0-9]+) 点 · .+\z').Groups['points'].Value)
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\AMF4 回放 · 1 路 · Ctrl 拖动 A，Alt 拖动 B\z' 'MCP single window playback title' 20)
        $windowCaptureDir = Get-New-TimelineCapture $recordingRoot $capturesBeforeWindow 'recording_save_window'
        $windowTrack = Assert-TimelineWindowCapture $windowCaptureDir 'xcp:obs_flags' 100.0 1000.0 'VerifyTimeline MCP single window capture'
        if ($windowPoints -ne $windowTrack.Samples) { throw "MCP single window UI points $windowPoints differ from MF4 samples $($windowTrack.Samples)" }
        Assert-TimelineAuditUnchanged $auditPath $auditBeforeRecordingMcp 5 'recording_save_window'
        Log -Level PASS -Message "VerifyTimeline recording_save_window saved and reopened $($windowTrack.Samples) flagged samples after clearing to one channel; audit unchanged"

        Click-UiaLabel $timeline.Ui $timeline.Daemon $timeline.Window '返回实时  F6'
        [void](Wait-UiaElement $timeline.Ui $timeline.Daemon $timeline.Window '录制窗口  F6')
        [void](Wait-UiaTextMatch $timeline.Ui $timeline.Daemon $timeline.Window '\A标定标记 4 个 · 可前后跳转预览\z' 'live markers after MCP single window save' 15)
        [void](Wait-UiaText $timeline.Ui $timeline.Daemon $timeline.Window '已选 1 路')

        $sampleStream = Invoke-TimelineTool $timeline $CliPath $Prefix 'mcp-recording-sample-stream' 'recording_sample_stream' @{}
        $sampleFrames = @(Assert-TimelineStreamEnvelope $sampleStream 'recording.sample_stream' 'recording_sample_stream')
        $lastSampleTimestamp = [int64](-1)
        foreach ($frame in $sampleFrames) {
            Assert-TimelineDaqFrame $frame 'recording_sample_stream frame'
            $timestamp = [int64](JsonField $frame 'timestamp_us')
            if ($timestamp -lt $lastSampleTimestamp) { throw 'recording_sample_stream timestamps moved backwards' }
            $lastSampleTimestamp = $timestamp
        }

        $telemetryStream = Invoke-TimelineTool $timeline $CliPath $Prefix 'mcp-telemetry-stream' 'telemetry_stream_values' @{}
        $telemetryFrames = @(Assert-TimelineStreamEnvelope $telemetryStream 'telemetry.stream_values' 'telemetry_stream_values')
        $lastTelemetryTimestamp = [int64](-1)
        $seenFlags = $false; $seenRpm = $false
        foreach ($frame in $telemetryFrames) {
            Assert-JsonKeys $frame @('frame', 'values') 'telemetry_stream_values frame'
            $source = JsonProperty $frame 'frame'
            Assert-TimelineDaqFrame $source 'telemetry_stream_values source'
            $timestamp = [int64](JsonField $source 'timestamp_us')
            if ($timestamp -lt $lastTelemetryTimestamp) { throw 'telemetry_stream_values timestamps moved backwards' }
            $lastTelemetryTimestamp = $timestamp
            $values = @(JsonProperty $frame 'values')
            if ($values.Count -lt 1 -or $values.Count -gt 16) { throw "telemetry_stream_values returned $($values.Count) signal values, expected 1..16" }
            foreach ($value in $values) {
                Assert-JsonKeys $value @('id', 'physical') 'telemetry_stream_values value'
                $id = JsonProperty $value 'id'
                Assert-JsonString $id 'telemetry_stream_values id'
                if ([string]::IsNullOrWhiteSpace([string]$id)) { throw 'telemetry_stream_values returned an empty id' }
                Assert-JsonNumber (JsonProperty $value 'physical') 'telemetry_stream_values physical'
                if ([string]$id -ceq 'xcp:obs_flags') { $seenFlags = $true }
                if ([string]$id -ceq 'xcp:obs_rpm') { $seenRpm = $true }
            }
        }
        if (-not $seenFlags -or -not $seenRpm) { throw 'telemetry_stream_values did not include both selected DAQ signals' }
        Assert-TimelineAuditUnchanged $auditPath $auditBeforeRecordingMcp 5 'recording sample and telemetry streams'
        Log -Level PASS -Message "VerifyTimeline recording_sample_stream returned $($sampleFrames.Count) DAQ frames and telemetry_stream_values returned $($telemetryFrames.Count) bounded frames with both signals; audit unchanged"
    } finally {
        if ($null -ne $timeline) { Stop-VerifiedUi $timeline }
    }
}

function FrameColors([IntPtr]$Window, [string]$Path) {
    [SmokeWindow]::DpiAware(); $size = [SmokeWindow]::ClientSize($Window); if ($size.Length -ne 2) { throw 'GetClientRect failed' }
    $width = [int]$size[0]; $height = [int]$size[1]; if ($width -le 0 -or $height -le 0) { throw "Invalid client size $width x $height" }
    $bitmap = New-Object Drawing.Bitmap $width, $height; $graphics = [Drawing.Graphics]::FromImage($bitmap); $colors = @{}
    try {
        $dc = $graphics.GetHdc()
        try { if (-not [SmokeWindow]::Capture($Window, $dc)) { throw 'PrintWindow returned false' } } finally { $graphics.ReleaseHdc($dc) }
        $bitmap.Save($Path, [Drawing.Imaging.ImageFormat]::Png)
        $step = [Math]::Max(4, [int][Math]::Ceiling([Math]::Min($width, $height) / 80.0))
        for ($y = 0; $y -lt $height; $y += $step) {
            for ($x = 0; $x -lt $width; $x += $step) {
                $pixel = $bitmap.GetPixel($x, $y)
                $key = (($pixel.R -shr 4) -shl 8) -bor (($pixel.G -shr 4) -shl 4) -bor ($pixel.B -shr 4)
                $colors[$key] = 1
            }
        }
        return [pscustomobject]@{ Width = $width; Height = $height; Colors = $colors.Count }
    } finally { $graphics.Dispose(); $bitmap.Dispose() }
}
function WaitWindow([int]$ProcessId, [string]$FramePath) {
    $deadline = [DateTime]::UtcNow.AddSeconds(30); $last = 'main window not found'
    do {
        $window = [SmokeWindow]::Find($ProcessId)
        if ([SmokeWindow]::Owned($window, $ProcessId)) {
            if ([SmokeWindow]::Responsive($window)) {
                try {
                    $frame = FrameColors $window $FramePath; $last = "client $($frame.Width) x $($frame.Height), $($frame.Colors) color buckets"
                    if ($frame.Colors -ge 6) { return [pscustomobject]@{ Window = $window; Width = $frame.Width; Height = $frame.Height; Colors = $frame.Colors } }
                } catch { $last = $_.Exception.Message }
            } else { $last = 'main window did not respond to WM_NULL' }
        }
        if ($script:ui.HasExited) { throw "UI PID $ProcessId exited before its first frame was captured" }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Unable to verify rendered first frame for openape-ui-gpui.exe PID ${ProcessId}: $last"
}
function Assert-JsonKeys($Value, [string[]]$Expected, [string]$Label) {
    if ($null -eq $Value) { throw "$Label is missing" }
    $actual = @($Value.PSObject.Properties | ForEach-Object { $_.Name })
    if ($actual.Count -ne $Expected.Count) {
        throw "$Label has $($actual.Count) fields, expected $($Expected.Count): $($actual -join ',')"
    }
    foreach ($key in $Expected) {
        if ($actual -cnotcontains $key) { throw "$Label is missing field $key; got $($actual -join ',')" }
    }
}
function Assert-JsonString($Value, [string]$Label) {
    if ($Value -isnot [string]) { throw "$Label must be a string" }
}
function Assert-JsonBoolean($Value, [string]$Label) {
    if ($Value -isnot [bool]) { throw "$Label must be a boolean" }
}
function Assert-JsonInteger($Value, [string]$Label, [decimal]$Minimum = 0) {
    if ($null -eq $Value -or $Value -is [bool] -or $Value -is [string]) { throw "$Label must be an integer" }
    try { $number = [decimal]$Value } catch { throw "$Label must be an integer" }
    if ([decimal]::Truncate($number) -ne $number -or $number -lt $Minimum) {
        throw "$Label must be an integer >= $Minimum, got $Value"
    }
}
function Assert-JsonNumber($Value, [string]$Label) {
    if ($null -eq $Value -or $Value -is [bool] -or $Value -is [string]) { throw "$Label must be a finite number" }
    try { $number = [double]$Value } catch { throw "$Label must be a finite number" }
    if ([double]::IsNaN($number) -or [double]::IsInfinity($number)) { throw "$Label must be a finite number" }
}
function Assert-JsonArray($Value, [string]$Label) {
    if ($null -eq $Value -or $Value -isnot [System.Array]) { throw "$Label must be an array" }
}
function Assert-JsonEnum($Value, [string[]]$Allowed, [string]$Label) {
    Assert-JsonString $Value $Label
    if ($Allowed -cnotcontains $Value) { throw "$Label has unexpected value $Value" }
}
function Assert-JsonIndexSequence($Items, [string]$Label) {
    if ($Items.Count -eq 0) { return }
    $first = [decimal]$Items[0].index
    for ($index = 1; $index -lt $Items.Count; $index++) {
        if ([decimal]$Items[$index].index -ne ($first + $index)) { throw "$Label has a non-contiguous index at $index" }
    }
}
function Assert-AssistedRead([string]$Case, [string]$Text) {
    try { $result = $Text | ConvertFrom-Json -ErrorAction Stop }
    catch { throw "$Case did not return JSON: $($_.Exception.Message)" }
    Assert-JsonKeys $result @('schema_version','capability','truncated','redacted','data') "$Case envelope"
    Assert-JsonInteger $result.schema_version "$Case.schema_version"
    if ([decimal]$result.schema_version -ne 1) { throw "$Case schema_version=$($result.schema_version), expected 1" }
    Assert-JsonString $result.capability "$Case.capability"
    if ($result.capability.Replace('.','_') -cne $Case) { throw "$Case capability mismatch: $($result.capability)" }
    Assert-JsonBoolean $result.truncated "$Case.truncated"
    Assert-JsonBoolean $result.redacted "$Case.redacted"
    if ($Text -match '(?i)(?:[A-Za-z]:\\|\\\\|/(?:home|root|tmp|etc|var|usr|dev|mnt|Users)/|token=|password=|secret=|bearer\s|0x[0-9a-f]{8,}|(?:\d{1,3}\.){3}\d{1,3}|[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,})') {
        throw "$Case returned a private path, secret-like value, address, or identity"
    }
    $data = $result.data
    if ($Case -in @('session_health','diagnostics_metrics','diagnostics_faults','project_catalog','daq_events_query')) { return }
    switch ($Case) {
        'session_channels_list' {
            Assert-JsonKeys $data @('total','channels') "$Case.data"
            Assert-JsonInteger $data.total "$Case.data.total"
            Assert-JsonArray $data.channels "$Case.data.channels"
            $items = @($data.channels)
            if ([decimal]$items.Count -gt [decimal]$data.total) { throw "$Case channel count exceeds total" }
            for ($index = 0; $index -lt $items.Count; $index++) { Assert-JsonString $items[$index] "$Case.data.channels[$index]" }
        }
        'session_report' {
            Assert-JsonKeys $data @('channel','linked','capturing','info') "$Case.data"
            Assert-JsonString $data.channel "$Case.data.channel"
            Assert-JsonBoolean $data.linked "$Case.data.linked"
            Assert-JsonBoolean $data.capturing "$Case.data.capturing"
            if (-not $data.linked -or $null -eq $data.info) { throw "$Case expected a linked demo session without hardware" }
            Assert-JsonKeys $data.info @('resource','comm_mode_basic','max_cto','max_dto','protocol_version','transport_version') "$Case.data.info"
            foreach ($field in @('resource','comm_mode_basic','max_cto','max_dto')) {
                Assert-JsonInteger (JsonProperty $data.info $field) "$Case.data.info.$field"
            }
            foreach ($field in @('protocol_version','transport_version')) {
                $version = JsonProperty $data.info $field
                if ($null -ne $version) {
                    Assert-JsonKeys $version @('major','minor') "$Case.data.info.$field"
                    Assert-JsonInteger $version.major "$Case.data.info.$field.major"
                    Assert-JsonInteger $version.minor "$Case.data.info.$field.minor"
                }
            }
        }
        'calibration_audit_list' {
            Assert-JsonKeys $data @('total','entries') "$Case.data"
            Assert-JsonInteger $data.total "$Case.data.total"
            Assert-JsonArray $data.entries "$Case.data.entries"
            $items = @($data.entries)
            if ([decimal]$items.Count -gt [decimal]$data.total) { throw "$Case audit count exceeds total" }
            Assert-JsonIndexSequence $items "$Case.data.entries"
            $seen = 0
            for ($index = 0; $index -lt $items.Count; $index++) {
                $entry = $items[$index]
                Assert-JsonKeys $entry @('index','at','symbol','changed') "$Case.data.entries[$index]"
                Assert-JsonInteger $entry.index "$Case.data.entries[$index].index"
                Assert-JsonString $entry.at "$Case.data.entries[$index].at"
                Assert-JsonString $entry.symbol "$Case.data.entries[$index].symbol"
                Assert-JsonBoolean $entry.changed "$Case.data.entries[$index].changed"
                if ($entry.symbol -ceq 'cal_kp' -and $entry.changed) { $seen += 1 }
            }
            if ($seen -ne 1) { throw "$Case did not report the accepted cal_kp write" }
        }
        'calibration_page_get' {
            Assert-JsonKeys $data @('channel','page') "$Case.data"
            Assert-JsonString $data.channel "$Case.data.channel"
            if ([string]::IsNullOrWhiteSpace($data.channel)) { throw "$Case expected a non-empty demo channel without hardware" }
            Assert-JsonInteger $data.page "$Case.data.page"
            if ([decimal]$data.page -gt 255) { throw "$Case page is outside 0..=255" }
        }
        'adapter_capabilities' {
            Assert-JsonKeys $data @('config_revision','connection_epoch','versions_total','versions','instance_present','active_source','sources_total','sources') "$Case.data"
            foreach ($field in @('config_revision','connection_epoch','versions_total','sources_total')) {
                Assert-JsonInteger (JsonProperty $data $field) "$Case.data.$field"
            }
            Assert-JsonBoolean $data.instance_present "$Case.data.instance_present"
            if (-not $data.instance_present) { throw "$Case expected a live daemon instance" }
            Assert-JsonString $data.active_source "$Case.data.active_source"
            Assert-JsonArray $data.versions "$Case.data.versions"
            $versions = @($data.versions)
            if ($versions.Count -lt 1 -or [decimal]$versions.Count -gt [decimal]$data.versions_total) {
                throw "$Case version count is outside 1..=$($data.versions_total)"
            }
            for ($index = 0; $index -lt $versions.Count; $index++) { Assert-JsonInteger $versions[$index] "$Case.data.versions[$index]" }
            Assert-JsonArray $data.sources "$Case.data.sources"
            $sources = @($data.sources)
            if ($sources.Count -lt 1 -or [decimal]$sources.Count -gt [decimal]$data.sources_total) {
                throw "$Case source count is outside 1..=$($data.sources_total)"
            }
            Assert-JsonIndexSequence $sources "$Case.data.sources"
            for ($index = 0; $index -lt $sources.Count; $index++) {
                $entry = $sources[$index]
                $label = "$Case.data.sources[$index]"
                Assert-JsonKeys $entry @('index','source_id','active','enumeration','capabilities_total','capabilities','channels_total','channels') $label
                Assert-JsonInteger $entry.index "$label.index"
                Assert-JsonString $entry.source_id "$label.source_id"
                Assert-JsonBoolean $entry.active "$label.active"
                Assert-JsonEnum $entry.enumeration @('unsupported','empty','channels','failed','unknown') "$label.enumeration"
                Assert-JsonInteger $entry.capabilities_total "$label.capabilities_total"
                Assert-JsonArray $entry.capabilities "$label.capabilities"
                $capabilities = @($entry.capabilities)
                if ([decimal]$capabilities.Count -gt [decimal]$entry.capabilities_total) { throw "$label capabilities exceed total" }
                for ($cap = 0; $cap -lt $capabilities.Count; $cap++) {
                    Assert-JsonEnum $capabilities[$cap] @('enumerate','raw_receive','raw_transmit','xcp_commands','dto_stream','signal_values','write','unknown') "$label.capabilities[$cap]"
                }
                Assert-JsonInteger $entry.channels_total "$label.channels_total"
                Assert-JsonArray $entry.channels "$label.channels"
                $channels = @($entry.channels)
                if ([decimal]$channels.Count -gt [decimal]$entry.channels_total) { throw "$label channels exceed total" }
                for ($channel = 0; $channel -lt $channels.Count; $channel++) { Assert-JsonString $channels[$channel] "$label.channels[$channel]" }
            }
        }
        'configuration_read' {
            Assert-JsonKeys $data @('schema_version','backend','connection','xcp_udp_headered','dto_header','tx_id','rx_id','daq_event','address_extension','daq_timestamp') "$Case.data"
            Assert-JsonInteger $data.schema_version "$Case.data.schema_version"
            if ([decimal]$data.schema_version -lt 1) { throw "$Case schema_version must be positive" }
            Assert-JsonEnum $data.backend @('socketcan','zlg','udp','idle','unknown') "$Case.data.backend"
            Assert-JsonEnum $data.connection @('idle','channel','replay','xcp_udp','socketcand','invalid') "$Case.data.connection"
            Assert-JsonBoolean $data.xcp_udp_headered "$Case.data.xcp_udp_headered"
            Assert-JsonEnum $data.dto_header @('none','standard','xcplite','unknown') "$Case.data.dto_header"
            foreach ($field in @('tx_id','rx_id','daq_event','address_extension')) {
                Assert-JsonInteger (JsonProperty $data $field) "$Case.data.$field"
            }
            Assert-JsonBoolean $data.daq_timestamp "$Case.data.daq_timestamp"
        }
        'adapter_config_effective' {
            Assert-JsonKeys $data @('schema_version','config_revision','backend','channel_present','timeout_ms','reconnect_attempts','reconnect_delay_ms','fields_total','fields') "$Case.data"
            Assert-JsonInteger $data.schema_version "$Case.data.schema_version"
            if ([decimal]$data.schema_version -lt 1) { throw "$Case schema_version must be positive" }
            Assert-JsonInteger $data.config_revision "$Case.data.config_revision"
            Assert-JsonEnum $data.backend @('socketcan','zlg','udp','idle','unknown') "$Case.data.backend"
            Assert-JsonBoolean $data.channel_present "$Case.data.channel_present"
            if ($null -ne $data.timeout_ms) { Assert-JsonInteger $data.timeout_ms "$Case.data.timeout_ms" }
            Assert-JsonInteger $data.reconnect_attempts "$Case.data.reconnect_attempts"
            Assert-JsonInteger $data.reconnect_delay_ms "$Case.data.reconnect_delay_ms"
            Assert-JsonInteger $data.fields_total "$Case.data.fields_total"
            Assert-JsonArray $data.fields "$Case.data.fields"
            $items = @($data.fields)
            if ([decimal]$items.Count -gt [decimal]$data.fields_total) { throw "$Case field count exceeds total" }
            Assert-JsonIndexSequence $items "$Case.data.fields"
            for ($index = 0; $index -lt $items.Count; $index++) {
                $entry = $items[$index]
                $label = "$Case.data.fields[$index]"
                Assert-JsonKeys $entry @('index','can_id','extended','frame_len','start_bit','width','endian','signed','scale','offset','has_mux','mux_value') $label
                Assert-JsonInteger $entry.index "$label.index"
                Assert-JsonInteger $entry.can_id "$label.can_id"
                Assert-JsonBoolean $entry.extended "$label.extended"
                Assert-JsonInteger $entry.frame_len "$label.frame_len"
                Assert-JsonInteger $entry.start_bit "$label.start_bit"
                Assert-JsonInteger $entry.width "$label.width"
                Assert-JsonEnum $entry.endian @('little','big','unknown') "$label.endian"
                Assert-JsonBoolean $entry.signed "$label.signed"
                if ($null -ne $entry.scale) { Assert-JsonNumber $entry.scale "$label.scale" }
                if ($null -ne $entry.offset) { Assert-JsonNumber $entry.offset "$label.offset" }
                Assert-JsonBoolean $entry.has_mux "$label.has_mux"
                if ($null -ne $entry.mux_value) {
                    Assert-JsonInteger $entry.mux_value "$label.mux_value" ([decimal]::MinValue)
                    if (-not $entry.has_mux) { throw "$label mux_value requires has_mux" }
                }
            }
        }
        'adapter_config_transactions' {
            Assert-JsonKeys $data @('config_revision','frozen','transactions_total','transactions') "$Case.data"
            Assert-JsonInteger $data.config_revision "$Case.data.config_revision"
            Assert-JsonBoolean $data.frozen "$Case.data.frozen"
            Assert-JsonInteger $data.transactions_total "$Case.data.transactions_total"
            Assert-JsonArray $data.transactions "$Case.data.transactions"
            $items = @($data.transactions)
            if ([decimal]$items.Count -gt [decimal]$data.transactions_total) { throw "$Case transaction count exceeds total" }
            Assert-JsonIndexSequence $items "$Case.data.transactions"
            for ($index = 0; $index -lt $items.Count; $index++) {
                $entry = $items[$index]
                $label = "$Case.data.transactions[$index]"
                Assert-JsonKeys $entry @('index','kind','outcome','device_state','open','reviewed','disconnect_required') $label
                Assert-JsonInteger $entry.index "$label.index"
                Assert-JsonEnum $entry.kind @('software','device','unknown') "$label.kind"
                Assert-JsonEnum $entry.outcome @('pending','applied','restored','failed','unknown','aborted','expired_on_restart') "$label.outcome"
                Assert-JsonEnum $entry.device_state @('unspecified','not_dispatched','confirmed','restored','unknown') "$label.device_state"
                Assert-JsonBoolean $entry.open "$label.open"
                Assert-JsonBoolean $entry.reviewed "$label.reviewed"
                Assert-JsonBoolean $entry.disconnect_required "$label.disconnect_required"
            }
        }
        default { throw "Unhandled assisted read query: $Case" }
    }
}
$exitCode = 1
try {
    $resolvedBin = [IO.Path]::GetFullPath($BinDir)
    $resolvedOut = if ($OutputDirectory) { [IO.Path]::GetFullPath($OutputDirectory) } else { Join-Path (Split-Path -Parent $PSScriptRoot) 'tmp\desktop-smoke' }
    [void](New-Item -ItemType Directory -Path $resolvedOut -Force)
    $prefix = Join-Path $resolvedOut ('desktop-smoke-{0}-{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $PID)
    $script:log = "$prefix.log"; [IO.File]::WriteAllText($script:log, '', $script:utf8)
    $uiPath = Join-Path $resolvedBin 'openape-ui-gpui.exe'; $script:daemonPath = Join-Path $resolvedBin 'openaped.exe'
    foreach ($path in @($uiPath, $script:daemonPath)) { if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing executable: $path" } }
    $cliPath = $null; $replayPath = $null; $dbcPath = $null; $a2lPath = $null
    if ($VerifyWorkspace) {
        $cliPath = Join-Path $resolvedBin 'openape.exe'
        if (-not (Test-Path -LiteralPath $cliPath -PathType Leaf)) { throw "Missing executable: $cliPath" }
        $replayPath = Resolve-SmokeInput $resolvedBin 'desktop-demo.asc' 'fixtures\replay\desktop-demo.asc'
        $dbcPath = Resolve-SmokeInput $resolvedBin 'typical.dbc' 'fixtures\dbc\typical.dbc'
        $a2lPath = Resolve-SmokeInput $resolvedBin 'elf-export-golden.a2l' 'fixtures\a2l\elf-export-golden.a2l'
    }
    $editorState = $null; $uiRecord = $null
    if ($VerifyEditor -or $VerifyAssist -or $VerifyArchive) {
        $editorState = "$prefix.editor-state"
        if (Test-Path -LiteralPath $editorState) { throw "Editor state directory already exists: $editorState" }
        [void](New-Item -ItemType Directory -Path $editorState)
        Log "VerifyEditor state directory $editorState"
    }
    Log "BinDir=$resolvedBin"; Add-WindowHelper
    if ($VerifyAssist -or $VerifyArchive -or $VerifyTimeline) {
        Add-Type -AssemblyName UIAutomationClient
        Add-Type -AssemblyName UIAutomationTypes
        $cliPath = Join-Path $resolvedBin 'openape.exe'
        if ($VerifyAssist -or $VerifyArchive -or $VerifyTimeline) {
            $probe = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
            $probe.Start()
            $env:OPENAPE_ASSIST_PORT = [string]$probe.LocalEndpoint.Port
            $probe.Stop()
        }
    }
    do {
        $script:listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
        $script:listener.ExclusiveAddressUse = $true; $script:listener.Start()
        $script:occupied = ([Net.IPEndPoint]$script:listener.LocalEndpoint).Port
        if ($script:occupied -gt 65527) { $script:listener.Stop() }
    } while ($script:occupied -gt 65527)
    Log -Level PASS -Message "Occupied 127.0.0.1:$($script:occupied)"
    foreach ($name in @('OPENAPE_PORT', 'OPENAPE_DAEMON', 'OPENAPE_UI_DIR')) { $script:saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }
    try {
        [Environment]::SetEnvironmentVariable('OPENAPE_PORT', [string]$script:occupied, 'Process')
        [Environment]::SetEnvironmentVariable('OPENAPE_DAEMON', $null, 'Process'); [Environment]::SetEnvironmentVariable('OPENAPE_UI_DIR', $null, 'Process')
        $uiArgs = if ($VerifyEditor -or $VerifyAssist -or $VerifyArchive) { '--demo --state-dir "{0}"' -f $editorState } else { '--demo' }
        if ($VerifyAssistScript) {
            $luaPath = Resolve-SmokeInput $resolvedBin 'link-adapter.lua' 'fixtures\script-tasks\link-adapter.lua'
            $uiArgs += ' --script "{0}"' -f $luaPath
        }
        $script:ui = Start-Process -FilePath $uiPath -ArgumentList $uiArgs -WorkingDirectory $resolvedBin `
            -RedirectStandardOutput "$prefix.ui.stdout.log" -RedirectStandardError "$prefix.ui.stderr.log" -PassThru
        # Windows PowerShell needs an open process handle to retrieve ExitCode after exit.
        [void]$script:ui.Handle
    } finally {
        foreach ($name in @('OPENAPE_PORT', 'OPENAPE_DAEMON', 'OPENAPE_UI_DIR')) { [Environment]::SetEnvironmentVariable($name, $script:saved[$name], 'Process') }
    }
    Log -Level PASS -Message "Started UI PID $($script:ui.Id) with $uiArgs"
    if ($VerifyEditor -or $VerifyAssist -or $VerifyArchive) {
        $deadline = [DateTime]::UtcNow.AddSeconds(5)
        do {
            $owned = Proc $script:ui.Id $uiPath
            if ($owned) { $uiRecord = Record $owned; break }
            $script:ui.Refresh(); if ($script:ui.HasExited) { throw "UI PID $($script:ui.Id) exited before ownership verification" }
            Start-Sleep -Milliseconds 100
        } while ([DateTime]::UtcNow -lt $deadline)
        if (-not $uiRecord) { throw "Unable to verify UI PID $($script:ui.Id) creation time and path" }
        Log -Level PASS -Message "Verified self-started UI PID $($uiRecord.Id), path $($uiRecord.Path)"
    }
    $frame = WaitWindow $script:ui.Id "$prefix.first-frame.png"; $script:win = $frame.Window
    Log -Level PASS -Message ("Rendered first frame in main window 0x{0:X} ({1} x {2}, {3} color buckets)" -f $script:win.ToInt64(), $frame.Width, $frame.Height, $frame.Colors)
    $initial = WaitHealthy $script:ui.Id; Log -Level PASS -Message "Sidecar PID $($initial.Record.Id), healthy port $($initial.Port)"
    if (-not (StopOwned $initial.Record)) { throw "Unable to kill verified sidecar PID $($initial.Record.Id)" }; Log -Level PASS -Message "Killed verified sidecar PID $($initial.Record.Id)"
    $restarted = WaitHealthy -ParentId $script:ui.Id -OldPid $initial.Record.Id; Log -Level PASS -Message "Replacement sidecar PID $($restarted.Record.Id), healthy port $($restarted.Port)"
    if ($VerifyAssist) {
        [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '允许一次请求')
        Save-LayoutEvidence $uiRecord $restarted.Record $script:win "$prefix.layout-assist" @('允许一次请求')
        $auditPath = Join-Path $editorState 'write-audit.jsonl'
        if ($VerifyAssistScript) {
            $candidate = 'state_version=1; function init(c) return {} end; function step(s,b) return {{key="verified", physical=7}},{} end'
            $sourceHash = [Security.Cryptography.SHA256]::Create()
            try { $expectedDigest = [BitConverter]::ToString($sourceHash.ComputeHash($script:utf8.GetBytes($candidate))).Replace('-', '').ToLowerInvariant() }
            finally { $sourceHash.Dispose() }
            foreach ($stage in @('inspect','trial','deny','unchanged','deploy','rollback','restored')) {
                $op = switch ($stage) { 'deny' {'deploy'} 'unchanged' {'inspect'} 'restored' {'inspect'} default {$stage} }
                $source = if ($op -in @('trial','deploy')) { $candidate } else { '' }
                $params = @{name='script_host_runtime';arguments=@{operation=$op;source=$source}}
                $req = @{jsonrpc='2.0';id=1;method='tools/call';params=$params} | ConvertTo-Json -Depth 5 -Compress
                $base = "$prefix.script-$stage"
                [IO.File]::WriteAllText("$base.in",$req+[Environment]::NewLine,$script:utf8)
                Click-UiaLabel $uiRecord $restarted.Record $script:win '允许一次请求'
                Start-Sleep -Milliseconds 300
                $client = Start-Process -FilePath $cliPath -ArgumentList 'mcp' -WorkingDirectory $resolvedBin -RedirectStandardInput "$base.in" -RedirectStandardOutput "$base.out" -PassThru
                try {
                    $choice = if ($stage -eq 'deny') { '拒绝' } else { '确认本次' }
                    Click-UiaLabel $uiRecord $restarted.Record $script:win $choice
                    if (-not $client.WaitForExit(12000)) { throw "MCP Lua timeout $stage" }
                } finally {
                    if (-not $client.HasExited) { $client.Kill(); [void]$client.WaitForExit(5000) }
                }
                $row = Get-Content -Encoding UTF8 "$base.out" | ConvertFrom-Json
                if ($row.id -ne 1 -or $row.result.isError -ne ($stage -eq 'deny') -or (Test-Path $auditPath)) { throw "Unexpected Lua result or ECU write $stage" }
                if ($stage -eq 'deny') {
                    if ($row.result.structuredContent.mcp_code -cne 'MCP_DENIED') { throw 'Lua denial not confirmed' }
                } else {
                    $receipt = $row.result.content[0].text | ConvertFrom-Json
                    if ($stage -eq 'inspect') {
                        $original = $receipt.source_digest
                        if ($original -cnotmatch '^[a-f0-9]{64}$' -or $original -eq $expectedDigest) { throw 'Invalid initial Lua digest' }
                    }
                    $expected = if ($stage -eq 'deploy') { $expectedDigest } else { $original }
                    $generation = if ($stage -in @('rollback','restored')) { 2 } elseif ($stage -eq 'deploy') { 1 } else { 0 }
                    if ($receipt.operation -cne $op -or $receipt.generation -ne $generation -or $receipt.source_digest -cne $expected) { throw "Lua version mismatch $stage" }
                    if ($stage -eq 'trial' -and ($receipt.trial_outputs -ne 1 -or $receipt.trial_intents -ne 0)) { throw 'Lua trial output mismatch' }
                }
                Log -Level PASS -Message "Lua MCP $stage"
            }
            # 同一 stdio 进程预排一条写入。撤回本轮邀请后，该命令必须离线失败。
            foreach ($interrupt in @('takeover','disconnect')) {
                $base = "$prefix.feed-$interrupt"
                $subscribe = @{jsonrpc='2.0';id=1;method='tools/call';params=@{name='operation_history';arguments=@{follow_seconds=20};_meta=@{progressToken='watch'}}} | ConvertTo-Json -Depth 6 -Compress
                $queued = @{jsonrpc='2.0';id=2;method='tools/call';params=@{name='calibration_write';arguments=@{symbol='cal_kp';expected=1.5;value=2.5}}} | ConvertTo-Json -Depth 6 -Compress
                [IO.File]::WriteAllLines("$base.in",[string[]]@($subscribe,$queued),$script:utf8)
                Click-UiaLabel $uiRecord $restarted.Record $script:win '允许一次请求'
                Start-Sleep -Milliseconds 300
                $client = Start-Process -FilePath $cliPath -ArgumentList 'mcp' -WorkingDirectory $resolvedBin -RedirectStandardInput "$base.in" -RedirectStandardOutput "$base.out" -PassThru
                try {
                    Click-UiaLabel $uiRecord $restarted.Record $script:win '确认本次'
                    $limit = [DateTime]::UtcNow.AddSeconds(8)
                    while ((Get-Item -LiteralPath "$base.out").Length -eq 0) {
                        if ($client.HasExited -or [DateTime]::UtcNow -gt $limit) { throw "No progress before $interrupt" }
                        Start-Sleep -Milliseconds 100
                    }
                    if ($interrupt -eq 'takeover') {
                        Save-LayoutEvidence $uiRecord $restarted.Record $script:win "$prefix.layout-takeover" @('人工接管')
                        Click-UiaLabel $uiRecord $restarted.Record $script:win '人工接管'
                    } else { $client.Kill() }
                    if (-not $client.WaitForExit(8000)) { throw "Live history did not stop after $interrupt" }
                } finally {
                    if (-not $client.HasExited) { $client.Kill(); [void]$client.WaitForExit(5000) }
                }
                $frames = @(Get-Content -Encoding UTF8 "$base.out" | ForEach-Object { $_ | ConvertFrom-Json })
                $first = $frames[0].params.message | ConvertFrom-Json
                if ($first.type -ne 'snapshot' -or $first.watermark -lt 1) { throw 'Missing shared snapshot' }
                if ($interrupt -eq 'takeover') {
                    $watermark = $first.watermark
                    if ($frames[-2].id -ne 1 -or $frames[-2].result.structuredContent.mcp_code -ne 'MCP_STOP' -or
                        $frames[-1].id -ne 2 -or $frames[-1].result.structuredContent.mcp_code -ne 'MCP_OFFLINE') { throw 'Old session command was not invalidated' }
                } elseif ($first.watermark -le $watermark -or $first.events.action -notcontains 'taken_over' -or
                          $first.events.action -notcontains 'disconnected' -or $first.events.action -notcontains 'resynced') {
                    throw 'Missing takeover, disconnect or synchronization after a new invitation'
                }
                [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '允许一次请求')
                if ((Find-UiaElement $script:win '确认本次') -or (Test-Path $auditPath)) { throw 'Unexpected write after interruption' }
                Log -Level PASS -Message "Live history $interrupt watermark $($first.watermark)"
            }
        }
        Click-UiaLabel $uiRecord $restarted.Record $script:win '本机诊断'
        $localQueries = @('健康状态','运行指标','最近故障','工程目录','DAQ 事件','通道列表','会话参数','写入审计摘要','当前标定页','适配能力','配置摘要','适配有效值','配置事务')
        # 13 个诊断按钮会折行；逐项按 UIA 矩形核验可见且位于客户区，不假定同一行或固定坐标。
        foreach ($title in $localQueries) {
            $hit = Wait-UiaElement $uiRecord $restarted.Record $script:win $title
            [void](Convert-RectToClient $script:win $hit.Rect)
        }
        foreach ($title in $localQueries) {
            Click-UiaLabel $uiRecord $restarted.Record $script:win $title
            Click-UiaLabel $uiRecord $restarted.Record $script:win "清除${title}结果"
            Log -Level PASS -Message "Local query $title"
        }
        Log -Level PASS -Message "Local queries verified across wrapped rows: $($localQueries.Count)"
        Click-UiaLabel $uiRecord $restarted.Record $script:win '收起诊断'
        Click-UiaLabel $uiRecord $restarted.Record $script:win '允许一次请求'
        Click-UiaLabel $uiRecord $restarted.Record $script:win '人工接管'
        [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '允许一次请求')
        $readCases = @("session_health","diagnostics_metrics","diagnostics_faults","project_catalog","daq_events_query","session_channels_list","session_report","calibration_audit_list","calibration_page_get","adapter_capabilities","configuration_read","adapter_config_effective","adapter_config_transactions")
        $viewCases = @("workbench_pages","workbench_selection","workbench_timeline_cursors")
        foreach ($case in @("reject","disconnect","emergency","status","group","selection","invalid-marker","range","write","marker","history","follow") + $readCases + $viewCases){
            if ($case -eq 'write') {
                Click-UiaLabel $uiRecord $restarted.Record $script:win 'xcp:obs_rpm'
                Start-Sleep -Milliseconds 500
                [void](FrameColors $script:win "$prefix.before-write.png")
            }
            if ($case -eq 'selection') {
                Click-UiaLabel $uiRecord $restarted.Record $script:win '标定页'
                [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '申请写权')
                [void](FrameColors $script:win "$prefix.assist-calibration.png")
                Click-UiaLabel $uiRecord $restarted.Record $script:win 'cal_kp'
                Click-UiaLabel $uiRecord $restarted.Record $script:win '保存本页选量'
                Click-UiaLabel $uiRecord $restarted.Record $script:win '清空选量'
                Click-UiaLabel $uiRecord $restarted.Record $script:win '汇总各页'
                [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '✓  cal_kp')
                Click-UiaLabel $uiRecord $restarted.Record $script:win '清空选量'
            }
            Click-UiaLabel $uiRecord $restarted.Record $script:win '允许一次请求'
            Start-Sleep -Milliseconds 300
            $params=@{name='calibration_write';arguments=@{symbol='cal_kp';expected=1.5;value=2.5}}
            if ($case -eq 'range') { $params.arguments.value = 20000000000.0 }
            if ($case -eq 'group') { $params=@{name='workbench_group';arguments=@{page='工况 1';operation='create';group='动力';members=@()}} }
            if ($case -eq 'selection') { $params=@{name='calibration_selection';arguments=@{channel='A'}} }
            if ($case -eq 'marker') { $params=@{name='marker_preview';arguments=@{number=1;time_us=$readbackUs}} }
            if ($case -eq 'invalid-marker') { $params=@{name='marker_preview';arguments=@{number=99;time_us=123456}} }
            if ($case -eq 'follow') { $params=@{name='operation_history';arguments=@{follow_seconds=2};_meta=@{progressToken='feed'}} }
            if ($case -eq 'history') { $params=@{name='operation_history';arguments=@{}} }
            if ($case -in $viewCases) { $params=@{name=$case;arguments=@{operation='snapshot'}} }
            if ($case -eq 'workbench_pages') { $params.arguments = @{operation='add_page';name='MCP Preview'} }
            if ($case -eq 'workbench_timeline_cursors') { $params.arguments = @{operation='clear_cursors'} }
            if ($case -in $readCases) { $params=@{name=$case;arguments=@{}} }
            if ($case -eq 'status') { $params=@{name='session_status';arguments=@{}} }
            $req=@{jsonrpc='2.0';id=1;method='tools/call';params=$params}|ConvertTo-Json -Depth 6 -Compress
            [IO.File]::WriteAllText("$prefix.$case.in",$req+[Environment]::NewLine,$script:utf8)
            $mcp=Start-Process -FilePath $cliPath -ArgumentList 'mcp' -WorkingDirectory $resolvedBin -RedirectStandardInput "$prefix.$case.in" -RedirectStandardOutput "$prefix.$case.out" -PassThru
            if ($case -eq 'disconnect') {
                [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '确认本次')
                $mcp.Kill()
                if (-not $mcp.WaitForExit(5000)) { throw 'MCP disconnect fixture did not exit' }
                [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '允许一次请求')
                if ((Find-UiaElement $script:win '确认本次') -or (Test-Path $auditPath)) {
                    throw 'Disconnected approval still active or wrote to device'
                }
                Log -Level PASS -Message 'MCP disconnect invalidated pending write'
                continue
            }
            $choice='确认本次'
            if ($case -eq 'reject') { $choice='拒绝' }
            if ($case -eq 'emergency') { $choice='紧急停止' }
            if ($case -eq 'status') {
                Click-UiaLabel $uiRecord $restarted.Record $script:win '暂停审批'
                [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '恢复审批')
                if ((Find-UiaElement $script:win '确认本次') -or $mcp.HasExited) { throw 'Approval bypass while paused' }
                Click-UiaLabel $uiRecord $restarted.Record $script:win '恢复审批'
            }
            if ($case -eq 'emergency') {
                Click-UiaLabel $uiRecord $restarted.Record $script:win $choice -PendingProcess $mcp
            } elseif ($case -ne 'invalid-marker') {
                Click-UiaLabel $uiRecord $restarted.Record $script:win $choice
            }
            if (-not $mcp.WaitForExit(12000)) { throw 'mcp timeout' }
            $row=Get-Content -Encoding UTF8 "$prefix.$case.out" |ConvertFrom-Json
            if ($case -eq 'follow') {
                $lines = @(Get-Content -Encoding UTF8 "$prefix.$case.out" | ForEach-Object { $_ | ConvertFrom-Json })
                $row = $lines[-1]
                $feed = $row.result.content[0].text | ConvertFrom-Json
                if ($feed.frames[0].type -ne 'snapshot' -or $feed.frames.Count -lt 2 -or
                    $feed.frames[-1].type -ne 'event' -or $feed.gaps -ne 0 -or
                    $feed.watermark -ne $feed.frames[-1].event.seq -or
                    $lines.Count -ne ($feed.frames.Count + 1) -or
                    $row.result.content[0].text -match 'cal_kp|expected|before|after|write-audit') {throw 'Invalid live history feed'}
                for ($i=0; $i -lt $feed.frames.Count; $i++) {
                    if ($lines[$i].method -ne 'notifications/progress' -or $lines[$i].params.progressToken -ne 'feed' -or
                        $lines[$i].params.progress -ne ($i+1)) {throw 'Invalid progress notification'}
                }
            }
            if ($row.id -ne 1 -or $row.result.isError -ne ($case -in @('reject','emergency','invalid-marker','range'))) {throw "unexpected result $case"}
            if ($case -eq 'range') {
                $diagnostic = $row.result.structuredContent
                if ($diagnostic.code -ne 4015 -or $diagnostic.mcp_code -cne 'MCP_REJECTED' -or
                    $diagnostic.target.id -cne 'cal_kp' -or $diagnostic.target.field -cne 'values[0]' -or
                    $diagnostic.actual.value -ne 20000000000.0 -or $null -eq $diagnostic.expected -or
                    $diagnostic.execution -cne 'rejected' -or $diagnostic.recovery -cne 'not_required' -or
                    $diagnostic.auto_retry_allowed -ne $false -or $diagnostic.retry.kind -cne 'after_condition' -or
                    $row.result.content[0].text -notmatch '超出量程') {
                    throw 'Range error lost its shared diagnosis or manual retry condition'
                }
                if (Test-Path $auditPath) { throw 'Rejected range request created write audit' }
                [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '已核对结果')
                if (Find-UiaElement $script:win '允许一次请求') { throw 'Write failure bypassed manual reconciliation' }
                Click-UiaLabel $uiRecord $restarted.Record $script:win '已核对结果'
                [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '允许一次请求')
            }
            if ($case -eq 'invalid-marker' -and $row.result.content[0].text -notmatch 'MCP_STOP') {
                throw 'Missing marker must stop before approval'
            }
            if ($case -eq 'write') {
                if ($row.result.content[0].text -notmatch '(?m)^回读时间: ([0-9]+) µs\r?$') { throw 'Missing verified timestamp' }
                $readbackUs = [long]$Matches[1]
            }
            if ($case -eq 'marker') {
                if ($row.result.content[0].text -cne "已定位标记 #1 · $readbackUs µs") { throw 'Marker receipt mismatch' }
                [void](FrameColors $script:win "$prefix.marker.png")
                Click-UiaLabel $uiRecord $restarted.Record $script:win '协作记录'
                Click-UiaLabel $uiRecord $restarted.Record $script:win '更早记录'
                [void](FrameColors $script:win "$prefix.history.png")
                Click-UiaLabel $uiRecord $restarted.Record $script:win '回到最新'
                Click-UiaLabel $uiRecord $restarted.Record $script:win '收起记录'
            }
            if ($case -eq 'history') {
                $page = $row.result.content[0].text | ConvertFrom-Json
                if ($page.events.Count -lt 1 -or $page.events.Count -gt 32 -or $page.events[-1].seq -ne $page.last_seq) { throw 'Invalid history snapshot' }
                if ($row.result.content[0].text -match 'cal_kp|expected|before|after|write-audit') { throw 'Leaked write data' }
                for ($i = 1; $i -lt $page.events.Count; $i++) {
                    if ($page.events[$i].seq -ne ($page.events[$i-1].seq + 1)) { throw 'History sequence gap' }
                }
            }
            if ($case -in $readCases) {
                Assert-AssistedRead $case ([string]$row.result.content[0].text)
            }
            if ($case -in $viewCases) {
                $viewResult = $row.result.content[0].text | ConvertFrom-Json
                if ($viewResult.schema_version -ne 1 -or $viewResult.pages[$viewResult.active_page].name -ne 'MCP Preview') { throw "Unexpected page $case" }
                if ($case -eq 'workbench_timeline_cursors' -and ($null -ne $viewResult.cursors[0] -or $null -ne $viewResult.cursors[1])) { throw "Cursors not cleared" }
            }
            if ($case -notin @('write','marker','history','follow') -and $case -notin $readCases -and $case -notin $viewCases){if (Test-Path $auditPath) { throw "unexpected audit $case" }}
            if ($case -eq 'selection') {
                if ($row.result.content[0].text -notmatch 'cal_kp') { throw 'Missing selected symbol in receipt' }
                [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '✓  cal_kp')
                Click-UiaLabel $uiRecord $restarted.Record $script:win '观测'
            }
            if ($case -eq 'group') {
                if ($row.result.content[0].text -notmatch '动力') { throw 'Missing approved group in receipt' }
                Click-UiaLabel $uiRecord $restarted.Record $script:win '分组与共轴'
                [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '删除目标组')
                [void](FrameColors $script:win "$prefix.approved-group.png")
                Key-EditorWindow $uiRecord $restarted.Record $script:win 27
                Wait-UiaTextAbsent $uiRecord $restarted.Record $script:win '删除目标组' 'group panel after Escape'
                [void](Wait-UiaText $uiRecord $restarted.Record $script:win '动力 · 0 路')
            }
            Log -Level PASS -Message "MCP $case"
        }
        Click-UiaLabel $uiRecord $restarted.Record $script:win '浮动标定'
        [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '停靠')
        [void](FrameColors $script:win "$prefix.float.png")
        Click-UiaLabel $uiRecord $restarted.Record $script:win '停靠'
        [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '浮动标定')
        [void](FrameColors $script:win "$prefix.docked.png")
        Log -Level PASS -Message 'Floating and docking calibration'
function Find-NativeCalibrationWindow($UiRecord, [IntPtr]$MainWindow) {
    [SmokeWindow]::DpiAware()
    $processId = [int]$UiRecord.Id
    $processCondition = New-Object System.Windows.Automation.PropertyCondition -ArgumentList @(
        [System.Windows.Automation.AutomationElement]::ProcessIdProperty, $processId)
    $headerCondition = New-Object System.Windows.Automation.PropertyCondition -ArgumentList @(
        [System.Windows.Automation.AutomationElement]::NameProperty, '标定 · 独立窗口')
    $dockCondition = New-Object System.Windows.Automation.PropertyCondition -ArgumentList @(
        [System.Windows.Automation.AutomationElement]::NameProperty, '停靠')
    $formCondition = New-Object System.Windows.Automation.PropertyCondition -ArgumentList @(
        [System.Windows.Automation.AutomationElement]::NameProperty, '查询写权与标定量')
    try {
        $windows = [System.Windows.Automation.AutomationElement]::RootElement.FindAll(
            [System.Windows.Automation.TreeScope]::Children, $processCondition)
    } catch {
        return $null
    }
    foreach ($candidate in $windows) {
        $current = $candidate.Current
        $handle = [IntPtr]$current.NativeWindowHandle
        if ($handle -eq [IntPtr]::Zero -or $handle -eq $MainWindow -or $current.IsOffscreen) { continue }
        if (-not [SmokeWindow]::Owned($handle, $processId)) { continue }
        if ([string]$current.Name -eq 'OpenAPE · 标定') {
            return [pscustomobject]@{ Window = $handle; Element = $candidate }
        }
        $header = $candidate.FindFirst(
            [System.Windows.Automation.TreeScope]::Descendants, $headerCondition)
        if ($null -ne $header) {
            return [pscustomobject]@{ Window = $handle; Element = $candidate }
        }
        $dock = $candidate.FindFirst(
            [System.Windows.Automation.TreeScope]::Descendants, $dockCondition)
        $form = $candidate.FindFirst(
            [System.Windows.Automation.TreeScope]::Descendants, $formCondition)
        if ($null -ne $dock -and $null -ne $form) {
            return [pscustomobject]@{ Window = $handle; Element = $candidate }
        }
    }
    return $null
}

function Wait-NativeCalibrationWindow($UiRecord, $DaemonRecord, [IntPtr]$MainWindow, [int]$Seconds = 12) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        if (-not (Alive $UiRecord)) { throw "UI PID $($UiRecord.Id) exited while opening the calibration window" }
        if (-not (Alive $DaemonRecord)) { throw "Daemon PID $($DaemonRecord.Id) exited while opening the calibration window" }
        $native = Find-NativeCalibrationWindow $UiRecord $MainWindow
        if ($null -ne $native -and
            [SmokeWindow]::Owned($native.Window, [int]$UiRecord.Id) -and
            [SmokeWindow]::Responsive($native.Window)) {
            $rect = $native.Element.Current.BoundingRectangle
            if ($rect.Width -gt 0 -and $rect.Height -gt 0 -and -not $native.Element.Current.IsOffscreen) {
                return $native
            }
        }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    throw 'Independent calibration window did not appear in the verified UI process'
}

function Wait-NativeCalibrationClosed($UiRecord, [IntPtr]$MainWindow, [IntPtr]$NativeWindow, [int]$Seconds = 10) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        $remaining = Find-NativeCalibrationWindow $UiRecord $MainWindow
        $owned = [SmokeWindow]::Owned($NativeWindow, [int]$UiRecord.Id)
        if ($null -eq $remaining -and -not $owned) { return }
        if ($script:ui.HasExited) { throw "UI PID $($UiRecord.Id) exited while closing the calibration window" }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Independent calibration window 0x$($NativeWindow.ToInt64().ToString('X')) remained open"
}

function Wait-NativeUiaElement($UiRecord, $DaemonRecord, [IntPtr]$NativeWindow, [string]$Label, [int]$Seconds = 8) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    do {
        if (-not (Alive $UiRecord) -or -not (Alive $DaemonRecord)) {
            throw 'Verified UI or daemon stopped while inspecting the calibration window'
        }
        if (-not [SmokeWindow]::Owned($NativeWindow, [int]$UiRecord.Id) -or
            -not [SmokeWindow]::Responsive($NativeWindow)) {
            throw "Independent calibration window is not owned or responsive for UI PID $($UiRecord.Id)"
        }
        $hit = Find-UiaElement $NativeWindow $Label
        if ($null -ne $hit) { return $hit }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Missing or hidden independent calibration UIA element: $Label"
}

function Click-NativeUiaLabel($UiRecord, $DaemonRecord, [IntPtr]$NativeWindow, [string]$Label, [int]$Seconds = 8) {
    $hit = Wait-NativeUiaElement $UiRecord $DaemonRecord $NativeWindow $Label $Seconds
    $point = Convert-RectToClient $NativeWindow $hit.Rect
    if (-not [SmokeWindow]::Click($NativeWindow, $point.X, $point.Y)) {
        throw "Click ($($point.X),$($point.Y)) failed for independent calibration window"
    }
    Start-Sleep -Milliseconds 400
}

function Wait-MainCalibrationRestored($UiRecord, $DaemonRecord, [IntPtr]$MainWindow, [int]$Seconds = 10) {
    # 混合页停靠容器不向 UIA 暴露表单子树。先检查停靠状态，再进入标定页核验同一表单。
    [void](Wait-UiaElement $UiRecord $DaemonRecord $MainWindow '独立标定')
    [void](Wait-UiaElement $UiRecord $DaemonRecord $MainWindow '浮动标定')
    Click-UiaLabel $UiRecord $DaemonRecord $MainWindow '标定页'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $MainWindow '查询写权与标定量')
    Click-UiaLabel $UiRecord $DaemonRecord $MainWindow '混合页'
    [void](Wait-UiaElement $UiRecord $DaemonRecord $MainWindow '独立标定')
}

$nativeWindow = [IntPtr]::Zero
try {
    Click-UiaLabel $uiRecord $restarted.Record $script:win '独立标定'
    $native = Wait-NativeCalibrationWindow $uiRecord $restarted.Record $script:win
    $nativeWindow = $native.Window
    [void](Wait-NativeUiaElement $uiRecord $restarted.Record $nativeWindow '停靠')
    [void](Wait-NativeUiaElement $uiRecord $restarted.Record $nativeWindow '查询写权与标定量')
    Click-NativeUiaLabel $uiRecord $restarted.Record $nativeWindow '停靠'
    Wait-NativeCalibrationClosed $uiRecord $script:win $nativeWindow
    Wait-MainCalibrationRestored $uiRecord $restarted.Record $script:win
    $nativeWindow = [IntPtr]::Zero
    Log -Level PASS -Message 'Independent calibration window docked and main panel restored'

    Click-UiaLabel $uiRecord $restarted.Record $script:win '独立标定'
    $native = Wait-NativeCalibrationWindow $uiRecord $restarted.Record $script:win
    $nativeWindow = $native.Window
    [void](Wait-NativeUiaElement $uiRecord $restarted.Record $nativeWindow '停靠')
    [void](Wait-NativeUiaElement $uiRecord $restarted.Record $nativeWindow '查询写权与标定量')
    if (-not [SmokeWindow]::Close($nativeWindow)) {
        throw 'PostMessage(WM_CLOSE) failed for the independent calibration window'
    }
    Wait-NativeCalibrationClosed $uiRecord $script:win $nativeWindow
    Wait-MainCalibrationRestored $uiRecord $restarted.Record $script:win
    $nativeWindow = [IntPtr]::Zero
    if (-not (Alive $restarted.Record)) { throw 'Daemon exited after closing the independent calibration window' }
    if (-not [SmokeWindow]::Owned($script:win, [int]$uiRecord.Id) -or
        -not [SmokeWindow]::Responsive($script:win)) {
        throw 'Main window failed verification after closing the independent calibration window'
    }
    Log -Level PASS -Message 'Independent calibration window reopened, closed, and restored main panel'
} finally {
    if ($nativeWindow -ne [IntPtr]::Zero -and
        [SmokeWindow]::Owned($nativeWindow, [int]$uiRecord.Id)) {
        [void][SmokeWindow]::Close($nativeWindow)
    }
}
        Click-UiaLabel $uiRecord $restarted.Record $script:win '浮动标定'
        [void](Wait-UiaElement $uiRecord $restarted.Record $script:win '停靠标定')
        $entries = @(Get-Content -Encoding UTF8 $auditPath | ForEach-Object { $_ | ConvertFrom-Json })
        if ($entries.Count -ne 1 -or $entries[0].actor -notlike 'ai:mcp@*' -or
            $entries[0].symbol -ne 'cal_kp' -or $entries[0].before -ne '0000c03f' -or
            $entries[0].after -ne '00002040') { throw 'Unexpected MCP audit' }
    }
    if ($VerifyEditor) { Verify-Editor $uiRecord $restarted.Record $script:win $editorState $prefix }
    if (-not [SmokeWindow]::Owned($script:win, $script:ui.Id) -or -not [SmokeWindow]::Responsive($script:win)) { throw 'Main window stopped responding after restart' }
    if (-not [SmokeWindow]::Close($script:win)) { throw 'PostMessage(WM_CLOSE) failed' }
    if (-not $script:ui.WaitForExit(10000)) { throw 'UI did not exit within 10 seconds after WM_CLOSE' }
    if ($script:ui.ExitCode -ne 0) { throw "UI failed during WM_CLOSE with exit code $($script:ui.ExitCode)" }
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    do {
        $children = @(Children $script:ui.Id $script:daemonPath); $alive = @($script:tracked | Where-Object { Alive $_ })
        if (-not $children.Count -and -not $alive.Count) { break }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($children.Count -or $alive.Count) { throw 'Sidecar remained after the UI window closed' }
    $script:ui.Dispose(); $script:ui = $null; $script:win = [IntPtr]::Zero
    if ($VerifyAssist) {
        $layoutPath = Join-Path $editorState 'desktop-layout.v1'
        $snapshot = Get-Content -Encoding UTF8 -LiteralPath $layoutPath
        if ($snapshot -cnotcontains 'view=mixed' -or $snapshot -cnotcontains 'surface=floating') {
            throw 'Missing mixed floating layout on shutdown'
        }
        $auditBefore = (Get-FileHash -LiteralPath $auditPath -Algorithm SHA256).Hash
        $reopen = Start-VerifiedUi 'Layout reopen' $uiPath ('--demo --state-dir "{0}"' -f $editorState) "$prefix.layout-reopen"
        try {
            Assert-VerifiedWindow $reopen.Ui $reopen.Daemon $reopen.Window
            foreach ($label in @('停靠标定','允许一次请求')) {
                [void](Wait-UiaElement $reopen.Ui $reopen.Daemon $reopen.Window $label)
            }
            if ((Find-UiaElement $reopen.Window '确认本次') -or (Find-UiaElement $reopen.Window '人工接管')) {
                throw 'Unexpected collaboration after reopening'
            }
            Click-UiaLabel $reopen.Ui $reopen.Daemon $reopen.Window '停靠标定'
            [void](Wait-UiaElement $reopen.Ui $reopen.Daemon $reopen.Window '浮动标定')
        } finally {
            Stop-VerifiedUi $reopen
        }
        if ((Get-FileHash -LiteralPath $auditPath -Algorithm SHA256).Hash -ne $auditBefore) {
            throw 'Write audit changed on layout reopen'
        }
        Log -Level PASS -Message 'Restored floating layout across processes without approval or writes'

        # P10.07: move the native calibration window, persist across a main-window close,
        # reopen it in the same process state directory and verify no approval or write resumed.
        $nativeState = "$prefix.native-state"
        if (Test-Path -LiteralPath $nativeState) { throw "Native layout state directory already exists: $nativeState" }
        [void](New-Item -ItemType Directory -Path $nativeState)
        $nativeLayoutPath = Join-Path $nativeState 'desktop-layout.v1'
        $nativeAuditPath = Join-Path $nativeState 'write-audit.jsonl'
        $nativeSession = Start-VerifiedUi 'Native layout' $uiPath ('--demo --state-dir "{0}"' -f $nativeState) "$prefix.native-layout"
        [void]$nativeSession.Process.Handle
        Assert-VerifiedWindow $nativeSession.Ui $nativeSession.Daemon $nativeSession.Window
        Click-UiaLabel $nativeSession.Ui $nativeSession.Daemon $nativeSession.Window '独立标定'
        $native = Wait-NativeCalibrationWindow $nativeSession.Ui $nativeSession.Daemon $nativeSession.Window
        $nativeWindow = $native.Window
        [void](Wait-NativeUiaElement $nativeSession.Ui $nativeSession.Daemon $nativeWindow '停靠')
        [void](Wait-NativeUiaElement $nativeSession.Ui $nativeSession.Daemon $nativeWindow '查询写权与标定量')
        $displays = @(Get-SmokeDisplays)
        $initialBounds = [SmokeWindow]::WindowBounds($nativeWindow)
        if ($initialBounds.Length -ne 4) { throw 'GetWindowRect failed before moving native calibration window' }
        $centerX = [int](($initialBounds[0] + $initialBounds[2]) / 2.0)
        $centerY = [int](($initialBounds[1] + $initialBounds[3]) / 2.0)
        $currentDisplay = $displays | Where-Object { Test-SmokePoint $_ $centerX $centerY } | Select-Object -First 1
        $targetDisplay = $null
        if ($displays.Count -gt 1) {
            $targetDisplay = $displays | Where-Object { $null -eq $currentDisplay -or $_.Left -ne $currentDisplay.Left -or $_.Top -ne $currentDisplay.Top } | Select-Object -First 1
        }
        if ($null -eq $targetDisplay) {
            $targetDisplay = $displays | Where-Object { $_.Primary } | Select-Object -First 1
        }
        if ($null -eq $targetDisplay) { $targetDisplay = $displays[0] }
        $width = [int]($initialBounds[2] - $initialBounds[0])
        $height = [int]($initialBounds[3] - $initialBounds[1])
        if ($displays.Count -gt 1) {
            $moveX = [int]($targetDisplay.Left + [Math]::Max(0, (($targetDisplay.Right - $targetDisplay.Left) - $width) / 2.0))
            $moveY = [int]($targetDisplay.Top + [Math]::Max(0, (($targetDisplay.Bottom - $targetDisplay.Top) - $height) / 2.0))
        } else {
            $moveX = [int]$targetDisplay.Left + 160
            $moveY = [int]$targetDisplay.Top + 120
        }
        $movedBounds = Move-NativeCalibrationWindow $nativeSession.Ui $nativeWindow $moveX $moveY $targetDisplay
        [void](FrameColors $nativeWindow "$prefix.native-moved.png")
        $nativeAuditBefore = if (Test-Path -LiteralPath $nativeAuditPath) {
            (Get-FileHash -LiteralPath $nativeAuditPath -Algorithm SHA256).Hash
        } else { '' }
        if (-not [SmokeWindow]::Close($nativeSession.Window)) { throw 'Failed to close the main window while the native calibration window was open' }
        $script:win = $nativeWindow
        Start-Sleep -Milliseconds 700
        if ($nativeSession.Process.HasExited) { throw 'UI exited when closing the main window while the native calibration window remained open' }
        if (-not [SmokeWindow]::Owned($nativeWindow, [int]$nativeSession.Ui.Id) -or -not [SmokeWindow]::Responsive($nativeWindow)) {
            throw 'Native calibration window did not survive main-window close'
        }
        # GPUI persists logical bounds while GetWindowRect uses physical pixels. Verify the
        # saved native placement here and compare physical bounds only after reopening.
        [void](Wait-NativeLayoutFile $nativeLayoutPath)
        if (-not [SmokeWindow]::Close($nativeWindow)) { throw 'Failed to close the persisted native calibration window' }
        Wait-VerifiedUiExit $nativeSession 'Native layout close' 10
        $nativeSession = $null; $nativeWindow = [IntPtr]::Zero

        $nativeReopen = Start-VerifiedUi 'Native layout reopen' $uiPath ('--demo --state-dir "{0}"' -f $nativeState) "$prefix.native-reopen"
        try {
            Assert-VerifiedWindow $nativeReopen.Ui $nativeReopen.Daemon $nativeReopen.Window
            $restoredNative = Wait-NativeCalibrationWindow $nativeReopen.Ui $nativeReopen.Daemon $nativeReopen.Window
            $restoredWindow = $restoredNative.Window
            if ((Find-UiaElement $nativeReopen.Window '确认本次') -or (Find-UiaElement $nativeReopen.Window '人工接管')) {
                throw 'Unexpected collaboration after reopening native calibration layout'
            }
            $restoredBounds = [SmokeWindow]::WindowBounds($restoredWindow)
            if ($restoredBounds.Length -ne 4) { throw 'GetWindowRect failed after reopening native calibration window' }
            $restoredX = [int](($restoredBounds[0] + $restoredBounds[2]) / 2.0)
            $restoredY = [int](($restoredBounds[1] + $restoredBounds[3]) / 2.0)
            if (-not (Test-SmokePoint $targetDisplay $restoredX $restoredY)) {
                throw "Reopened native calibration window center ($restoredX,$restoredY) left target display $($targetDisplay.Left),$($targetDisplay.Top)-$($targetDisplay.Right),$($targetDisplay.Bottom)"
            }
            if ([Math]::Abs($restoredBounds[0] - $movedBounds[0]) -gt 96 -or [Math]::Abs($restoredBounds[1] - $movedBounds[1]) -gt 96) {
                throw "Reopened native placement ($($restoredBounds[0]),$($restoredBounds[1])) did not restore ($($movedBounds[0]),$($movedBounds[1]))"
            }
            if ($displays.Count -gt 1) {
                Log -Level PASS -Message "Native calibration window physically moved to display $($targetDisplay.Left),$($targetDisplay.Top) and restored across processes"
            } else {
                Log -Level WARN -Message 'SKIP physical cross-screen: one display detected; native position and cross-process restoration were still verified'
            }
            Click-NativeUiaLabel $nativeReopen.Ui $nativeReopen.Daemon $restoredWindow '停靠'
            Wait-NativeCalibrationClosed $nativeReopen.Ui $nativeReopen.Window $restoredWindow
            Wait-MainCalibrationRestored $nativeReopen.Ui $nativeReopen.Daemon $nativeReopen.Window
            Stop-VerifiedUi $nativeReopen
            $nativeReopen = $null
            $nativeAuditAfter = if (Test-Path -LiteralPath $nativeAuditPath) {
                (Get-FileHash -LiteralPath $nativeAuditPath -Algorithm SHA256).Hash
            } else { '' }
            if ($nativeAuditAfter -ne $nativeAuditBefore) { throw 'Reopening native calibration layout resumed a write' }
        } finally {
            if ($null -ne $nativeReopen) {
                if ([SmokeWindow]::Owned($nativeReopen.Window, [int]$nativeReopen.Ui.Id)) { [void][SmokeWindow]::Close($nativeReopen.Window) }
            }
        }
        Log -Level PASS -Message 'Native calibration layout restored across processes without approval or writes'
    }
    if ($VerifyArchive) { Verify-ExperimentArchive $uiPath $cliPath $prefix }
    if ($VerifyWorkspace) { Verify-Workspace $uiPath $cliPath $prefix $replayPath $dbcPath $a2lPath }
    if ($VerifyAdvanced) { Verify-Advanced $uiPath $cliPath $prefix }
    if ($VerifyTimeline) { Verify-Timeline $uiPath $cliPath $prefix }
    if (-not $script:listener.Server.IsBound -or ([Net.IPEndPoint]$script:listener.LocalEndpoint).Port -ne $script:occupied) { throw 'Occupied-port listener was affected' }
    $client = New-Object Net.Sockets.TcpClient
    try { $client.Connect('127.0.0.1', $script:occupied) } catch { throw 'Occupied port no longer accepts connections' } finally { $client.Close() }
    Log -Level PASS -Message 'No residual sidecar; occupied port preserved'; $exitCode = 0
} catch { Log -Level FAIL -Message $_.Exception.Message } finally {
    if ($script:ui) {
        foreach ($item in @(Children $script:ui.Id $script:daemonPath)) { Track $item }
        try {
            $script:ui.Refresh()
            if (-not $script:ui.HasExited) {
                if ([SmokeWindow]::Owned($script:win, $script:ui.Id)) { [void][SmokeWindow]::Close($script:win) }
                if (-not $script:ui.WaitForExit(2000)) { $script:ui.Kill(); [void]$script:ui.WaitForExit(5000) }
            }
        } catch { Log -Level WARN -Message "Cleanup UI PID $($script:ui.Id): $($_.Exception.Message)" }
        if ($script:daemonPath) { foreach ($item in @(Children $script:ui.Id $script:daemonPath)) { Track $item } }
    }
    foreach ($item in $script:tracked) { try { if (StopOwned $item) { Log -Level WARN -Message "Cleanup killed openaped.exe PID $($item.Id)" } } catch { Log -Level WARN $_.Exception.Message } }
    if ($script:listener) { try { $script:listener.Stop() } catch {} }
    if ($script:ui) { $script:ui.Dispose() }
    Log "Result=$($(if ($exitCode -eq 0) { 'PASS' } else { 'FAIL' })) Log=$($script:log)"
}
exit $exitCode
