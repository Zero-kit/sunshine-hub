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

    [DllImport("user32.dll")]
    private static extern bool GetCursorInfo(ref Cursor cursor);
    [DllImport("user32.dll")]
    private static extern bool GetClipCursor(out Rect rect);
    [DllImport("user32.dll")]
    private static extern int GetSystemMetrics(int metric);

    public static string Mode() {
        var cursor = new Cursor { size = Marshal.SizeOf(typeof(Cursor)) };
        Rect clip;
        if (!GetCursorInfo(ref cursor) || !GetClipCursor(out clip)) return "unknown";
        if ((cursor.flags & 2) != 0) return "desktop"; // Touch or pen suppression
        int left = GetSystemMetrics(76), top = GetSystemMetrics(77);
        int width = GetSystemMetrics(78), height = GetSystemMetrics(79);
        if (width <= 0 || height <= 0) return "unknown";
        bool clipped = clip.left > left || clip.top > top ||
            clip.right < left + width || clip.bottom < top + height;
        return (cursor.flags & 1) == 0 || clipped ? "game" : "desktop";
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
