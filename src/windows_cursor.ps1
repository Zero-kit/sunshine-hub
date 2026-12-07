$ErrorActionPreference = 'Stop'
$created = $false
$signal = [Threading.EventWaitHandle]::new($false, [Threading.EventResetMode]::ManualReset, 'Local\HubCursor-@TAG@', [ref]$created)
if (!$created) { $signal.Dispose(); exit }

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

    [DllImport("user32.dll")]
    private static extern bool GetCursorInfo(ref Cursor cursor);
    [DllImport("user32.dll")]
    private static extern bool GetClipCursor(out Rect rect);
    [DllImport("user32.dll")]
    private static extern bool GetGUIThreadInfo(uint threadId, ref GuiThread thread);

    public static string Mode() {
        var cursor = new Cursor { size = Marshal.SizeOf(typeof(Cursor)) };
        if (!GetCursorInfo(ref cursor)) return "unknown";
        if ((cursor.flags & CursorSuppressed) != 0) return "desktop"; // Touch or pen.

        var thread = new GuiThread { size = Marshal.SizeOf(typeof(GuiThread)) };
        if (!GetGUIThreadInfo(0, ref thread) || thread.active == IntPtr.Zero) return "unknown";
        if ((thread.flags & (MoveSize | Menu | SystemMenu | PopupMenu)) != 0 ||
            thread.moveSize != IntPtr.Zero) return "desktop";

        if ((cursor.flags & CursorShowing) == 0 || cursor.handle == IntPtr.Zero) return "game";
        // A visible pointer can be confined to a monitor, a window or a drag.
        // A visible pointer pinned to a single pixel is still a view control.
        Rect clip;
        if (thread.capture == IntPtr.Zero && GetClipCursor(out clip) &&
            clip.right - clip.left == 1 && clip.bottom - clip.top == 1) return "game";
        return "desktop";
    }
}
'@

$dir = 'C:\Users\Public\Documents\HubCursor-@TAG@'
[void][IO.Directory]::CreateDirectory($dir)
$key = [Convert]::FromBase64String('@KEY@')
$auth = [Security.Cryptography.HMACSHA256]::new($key)
$ascii = [Text.Encoding]::ASCII
$last = ''
$candidate = ''
$sent = 0
$previous = $null
try {
    do {
        $mode = [HubCursor]::Mode()
        $now = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        if ($mode -eq $candidate -and ($mode -ne $last -or $now - $sent -ge 1500)) {
            $data = "${now}_$mode"
            $sig = [BitConverter]::ToString($auth.ComputeHash($ascii.GetBytes($data))).Replace('-', '')
            $file = [IO.Path]::Combine($dir, "${data}_$sig.state")
            try {
                [IO.File]::WriteAllBytes($file, [byte[]]@())
                if ($previous) { [IO.File]::Delete($previous) }
                $previous = $file
                $last = $mode
                $sent = $now
            } catch [IO.IOException] {
                try { [IO.File]::Delete($file) } catch [IO.IOException] {}
            }
        }
        $candidate = $mode
    } until ($signal.WaitOne(55))
} finally {
    $auth.Dispose()
    $signal.Dispose()
    if ($previous) { [IO.File]::Delete($previous) }
    try { [IO.Directory]::Delete($dir, $false) } catch [IO.IOException] {}
}
