$ErrorActionPreference = 'Stop'
$created = $false
$signal = [Threading.EventWaitHandle]::new($false, [Threading.EventResetMode]::ManualReset, 'Local\HubCursor-@TAG@', [ref]$created)
if (!$created) { $signal.Dispose(); exit }

$sunshineId = $null
$dir = 'C:\Users\Public\Documents\HubCursor-@TAG@'
$auth = $null
$previous = $null
try {
    # Monitor the Sunshine instance that launched the worker. Process listing
    # also works when Sunshine runs as SYSTEM and this worker runs as the user.
    try {
        $current = Get-CimInstance Win32_Process -Filter "ProcessId=$PID"
        $parent = Get-Process -Id $current.ParentProcessId
        if ($parent.ProcessName -ieq 'sunshine') { $sunshineId = $parent.Id }
        $parent.Dispose()
    } catch {}

    Add-Type @'
using System;
using System.Runtime.InteropServices;

public static class HubCursor {
    [StructLayout(LayoutKind.Sequential)]
    private struct Cursor {
        public int size, flags;
        public IntPtr handle;
        public int x, y;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct Rect { public int left, top, right, bottom; }

    [StructLayout(LayoutKind.Sequential)]
    private struct GuiThread {
        public int size, flags;
        public IntPtr active, focus, capture, menuOwner, moveSize, caret;
        public Rect caretRect;
    }

    private const int CursorShowing = 1, CursorSuppressed = 2;
    private const int MoveSize = 2, Menu = 4, SystemMenu = 8, PopupMenu = 16;
    private const int VirtualLeft = 76, VirtualTop = 77, VirtualWidth = 78, VirtualHeight = 79;

    [DllImport("user32.dll")]
    private static extern bool GetCursorInfo(ref Cursor cursor);
    [DllImport("user32.dll")]
    private static extern bool GetClipCursor(out Rect rect);
    [DllImport("user32.dll")]
    private static extern bool GetGUIThreadInfo(uint threadId, ref GuiThread thread);
    [DllImport("user32.dll")]
    private static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")]
    private static extern bool GetWindowRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")]
    private static extern int GetSystemMetrics(int metric);

    public static string Mode(out IntPtr foreground) {
        foreground = GetForegroundWindow();
        var thread = new GuiThread { size = Marshal.SizeOf(typeof(GuiThread)) };
        if (foreground == IntPtr.Zero || !GetGUIThreadInfo(0, ref thread) ||
            thread.active != foreground) return "unknown";
        if ((thread.flags & (MoveSize | Menu | SystemMenu | PopupMenu)) != 0 ||
            thread.moveSize != IntPtr.Zero || thread.caret != IntPtr.Zero) return "desktop";

        var cursor = new Cursor { size = Marshal.SizeOf(typeof(Cursor)) };
        if (!GetCursorInfo(ref cursor)) return "unknown";
        if ((cursor.flags & CursorSuppressed) != 0) return "desktop"; // Touch or pen.

        Rect clip;
        if (!GetClipCursor(out clip) || clip.right <= clip.left || clip.bottom <= clip.top) return "unknown";
        if (thread.capture == IntPtr.Zero && clip.right - clip.left == 1 && clip.bottom - clip.top == 1) {
            return foreground == GetForegroundWindow() ? "game" : "unknown";
        }
        if ((cursor.flags & CursorShowing) != 0 && cursor.handle != IntPtr.Zero) return "desktop";

        // Windows can hide the pointer while typing. Require additional evidence
        // that the foreground window confines it to less than the virtual desktop.
        int width = GetSystemMetrics(VirtualWidth), height = GetSystemMetrics(VirtualHeight);
        int left = GetSystemMetrics(VirtualLeft), top = GetSystemMetrics(VirtualTop);
        if (width <= 0 || height <= 0 || (clip.left <= left && clip.top <= top &&
            clip.right >= left + width && clip.bottom >= top + height)) return "desktop";

        Rect window;
        if (!GetWindowRect(foreground, out window) || foreground != GetForegroundWindow()) return "unknown";
        bool confined =
            clip.left >= window.left && clip.top >= window.top &&
            clip.right <= window.right && clip.bottom <= window.bottom;
        return confined ? "game" : "desktop";
    }
}
'@

    [void][IO.Directory]::CreateDirectory($dir)
    $key = [Convert]::FromBase64String('@KEY@')
    $auth = [Security.Cryptography.HMACSHA256]::new($key)
    $ascii = [Text.Encoding]::ASCII
    $last = ''
    $lastWindow = [IntPtr]::Zero
    $candidate = ''
    $candidateWindow = [IntPtr]::Zero
    $sent = 0
    $nextParentCheck = 0
    while (!$signal.WaitOne(0)) {
        $now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        if ($sunshineId -and $now -ge $nextParentCheck) {
            $parent = Get-Process -Id $sunshineId -ErrorAction SilentlyContinue
            if (!$parent) { break }
            $running = $parent.ProcessName -ieq 'sunshine'
            $parent.Dispose()
            if (!$running) { break }
            $nextParentCheck = $now + 1500
        }
        $foreground = [IntPtr]::Zero
        $mode = [HubCursor]::Mode([ref]$foreground)
        # A change of foreground window starts a new game-mode observation.
        $confirmed = $mode -eq $candidate -and ($mode -ne 'game' -or $foreground -eq $candidateWindow)
        $changed = $mode -ne $last -or ($mode -eq 'game' -and $foreground -ne $lastWindow)
        if ($confirmed -and ($changed -or $now - $sent -ge 1500)) {
            $data = "${now}_$mode"
            $sig = [BitConverter]::ToString($auth.ComputeHash($ascii.GetBytes($data))).Replace('-', '')
            $file = [IO.Path]::Combine($dir, "${data}_$sig.state")
            try {
                [IO.File]::WriteAllBytes($file, [byte[]]@())
                if ($previous) { [IO.File]::Delete($previous) }
                $previous = $file
                $last = $mode
                $lastWindow = $foreground
                $sent = $now
            } catch [IO.IOException] {
                try { [IO.File]::Delete($file) } catch [IO.IOException] {}
            }
        }
        $candidate = $mode
        $candidateWindow = $foreground
        if ($signal.WaitOne(55)) { break }
    }
} finally {
    try {
        if ($previous) { [IO.File]::Delete($previous) }
        [IO.Directory]::Delete($dir, $false)
    } catch [IO.IOException], [UnauthorizedAccessException] {
    } finally {
        if ($auth) { $auth.Dispose() }
        $signal.Dispose()
    }
}
