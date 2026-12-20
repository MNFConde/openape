[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][ValidateNotNullOrEmpty()][string]$BinDir,
    [string]$OutputDirectory = '',
    [switch]$VerifyEditor
)
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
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
using System.Runtime.InteropServices;
public static class SmokeWindow {
    private delegate bool EnumProc(IntPtr window, IntPtr parameter);
    [StructLayout(LayoutKind.Sequential)] private struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] private static extern bool EnumWindows(EnumProc callback, IntPtr parameter); [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window); [DllImport("user32.dll")] private static extern bool IsWindow(IntPtr window);
    [DllImport("user32.dll")] private static extern IntPtr GetWindow(IntPtr window, uint command); [DllImport("user32.dll")] private static extern bool GetWindowRect(IntPtr window, out Rect rectangle);
    [DllImport("user32.dll")] private static extern bool GetClientRect(IntPtr window, out Rect rectangle); [DllImport("user32.dll")] private static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
    [DllImport("user32.dll")] private static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] private static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr wParam, IntPtr lParam, uint flags, uint timeout, out IntPtr result); [DllImport("user32.dll")] private static extern bool PostMessage(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);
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
    public static int[] ClientSize(IntPtr window) { Rect rectangle; return GetClientRect(window, out rectangle) ? new int[] { rectangle.Right, rectangle.Bottom } : new int[0]; }
    public static bool Capture(IntPtr window, IntPtr dc) { return PrintWindow(window, dc, 3); }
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
function Assert-EditorWindow($UiRecord, $DaemonRecord, [IntPtr]$Window) {
    if (-not (Alive $UiRecord)) { throw "VerifyEditor UI PID $($UiRecord.Id) failed PID/creation/path verification" }
    if (-not (Alive $DaemonRecord)) { throw "VerifyEditor daemon PID $($DaemonRecord.Id) failed PID/creation/path verification" }
    if (-not [SmokeWindow]::Owned($Window, [int]$UiRecord.Id)) { throw "VerifyEditor window is not owned by verified UI PID $($UiRecord.Id)" }
    $size = [SmokeWindow]::ClientSize($Window)
    $width = if ($size.Length -eq 2) { [int]$size[0] } else { 0 }
    $height = if ($size.Length -eq 2) { [int]$size[1] } else { 0 }
    if ($width -ne 1650 -or $height -ne 1025) { throw "VerifyEditor requires an isolated 1650x1025 client window, got ${width}x${height}" }
    if (-not [SmokeWindow]::Responsive($Window)) { throw "VerifyEditor window did not respond for verified UI PID $($UiRecord.Id)" }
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
function Verify-Editor($UiRecord, $DaemonRecord, [IntPtr]$Window, [string]$StateDir, [string]$Prefix) {
    Assert-EditorWindow $UiRecord $DaemonRecord $Window
    Start-Sleep -Seconds 2
    $editorPath = "$Prefix.editor.png"; $readPath = "$Prefix.editor-read.png"
    $confirmPath = "$Prefix.editor-confirm.png"; $resultPath = "$Prefix.editor-result.png"
    $auditPath = Join-Path $StateDir 'write-audit.jsonl'
    Key-EditorWindow $UiRecord $DaemonRecord $Window 115
    Start-Sleep -Milliseconds 800
    [void](FrameColors $Window $editorPath)
    Click-EditorWindow $UiRecord $DaemonRecord $Window 593 183
    Click-EditorWindow $UiRecord $DaemonRecord $Window 500 231
    foreach ($character in 'cal_kp'.ToCharArray()) { Char-EditorWindow $UiRecord $DaemonRecord $Window ([int]$character) }
    Click-EditorWindow $UiRecord $DaemonRecord $Window 1190 231
    [void](FrameColors $Window $readPath)
    Click-EditorWindow $UiRecord $DaemonRecord $Window 630 281
    Key-EditorWindow $UiRecord $DaemonRecord $Window 8
    Char-EditorWindow $UiRecord $DaemonRecord $Window 54
    Click-EditorWindow $UiRecord $DaemonRecord $Window 830 463
    [void](FrameColors $Window $confirmPath)
    $beforeConfirm = @(Read-Audit $auditPath)
    if ($beforeConfirm.Count -ne 0) { throw "VerifyEditor wrote an audit entry before final confirmation ($($beforeConfirm.Count) found)" }
    Log -Level PASS -Message 'Editor audit empty before final confirmation'
    Click-EditorWindow $UiRecord $DaemonRecord $Window 830 463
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
    Click-EditorWindow $UiRecord $DaemonRecord $Window 692 183
    Assert-EditorWindow $UiRecord $DaemonRecord $Window
    Log -Level PASS -Message "VerifyEditor screenshots: $editorPath, $readPath, $confirmPath, $resultPath"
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
$exitCode = 1
try {
    $resolvedBin = [IO.Path]::GetFullPath($BinDir)
    $resolvedOut = if ($OutputDirectory) { [IO.Path]::GetFullPath($OutputDirectory) } else { Join-Path (Split-Path -Parent $PSScriptRoot) 'tmp\desktop-smoke' }
    [void](New-Item -ItemType Directory -Path $resolvedOut -Force)
    $prefix = Join-Path $resolvedOut ('desktop-smoke-{0}-{1}' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $PID)
    $script:log = "$prefix.log"; [IO.File]::WriteAllText($script:log, '', $script:utf8)
    $uiPath = Join-Path $resolvedBin 'openape-ui-gpui.exe'; $script:daemonPath = Join-Path $resolvedBin 'openaped.exe'
    foreach ($path in @($uiPath, $script:daemonPath)) { if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing executable: $path" } }
    $editorState = $null; $uiRecord = $null
    if ($VerifyEditor) {
        $editorState = "$prefix.editor-state"
        if (Test-Path -LiteralPath $editorState) { throw "Editor state directory already exists: $editorState" }
        [void](New-Item -ItemType Directory -Path $editorState)
        Log "VerifyEditor state directory $editorState"
    }
    Log "BinDir=$resolvedBin"; Add-WindowHelper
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
        $uiArgs = if ($VerifyEditor) { '--demo --state-dir "{0}"' -f $editorState } else { '--demo' }
        $script:ui = Start-Process -FilePath $uiPath -ArgumentList $uiArgs -WorkingDirectory $resolvedBin `
            -RedirectStandardOutput "$prefix.ui.stdout.log" -RedirectStandardError "$prefix.ui.stderr.log" -PassThru
    } finally {
        foreach ($name in @('OPENAPE_PORT', 'OPENAPE_DAEMON', 'OPENAPE_UI_DIR')) { [Environment]::SetEnvironmentVariable($name, $script:saved[$name], 'Process') }
    }
    Log -Level PASS -Message "Started UI PID $($script:ui.Id) with $uiArgs"
    if ($VerifyEditor) {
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
    if ($VerifyEditor) { Verify-Editor $uiRecord $restarted.Record $script:win $editorState $prefix }
    if (-not [SmokeWindow]::Owned($script:win, $script:ui.Id) -or -not [SmokeWindow]::Responsive($script:win)) { throw 'Main window stopped responding after restart' }
    if (-not [SmokeWindow]::Close($script:win)) { throw 'PostMessage(WM_CLOSE) failed' }
    if (-not $script:ui.WaitForExit(10000)) { throw 'UI did not exit within 10 seconds after WM_CLOSE' }
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    do {
        $children = @(Children $script:ui.Id $script:daemonPath); $alive = @($script:tracked | Where-Object { Alive $_ })
        if (-not $children.Count -and -not $alive.Count) { break }
        Start-Sleep -Milliseconds 150
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($children.Count -or $alive.Count) { throw 'Sidecar remained after the UI window closed' }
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
