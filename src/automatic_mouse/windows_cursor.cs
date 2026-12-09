using System;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Threading;

public static class HubCursor {
    private const string LegacyEvent = @"Local\HubCursor-@TAG@";
    private const string EventName = LegacyEvent + "-v2";
    private const string StatePath = @"C:\Users\Public\Documents\HubCursor-@TAG@";
    private const string LegacyReadyFile = "@LEGACY_READY@";
    private const string ReadyFile = "@READY@";
    private const string FaultFile = "@FAULT@";
    private const string MigrationProof = "@MIGRATION_PROOF@";
    private const int Interval = 55;

    public static int Main(string[] args) {
        FreeConsole();
        string operation = args.Length > 0 ? args[0] : "";
        bool verifying = operation == "verify" && (args.Length == 1 || args.Length == 2);
        bool starting = operation == "start" || operation == "start-clean" || verifying;
        try {
            if (operation == "stop" && (args.Length == 1 || (args.Length == 2 && args[1] == MigrationProof))) {
                Signal(EventName);
                Signal(LegacyEvent);
                return 0;
            }
            if (starting) {
                Directory.CreateDirectory(StatePath);
                File.Delete(Path.Combine(StatePath, FaultFile));
                string ready = Path.Combine(StatePath, ReadyFile);
                if (verifying) File.Delete(ready);
                int parent = SunshineParent();
                string watch = "watch " + parent.ToString(CultureInfo.InvariantCulture);
                if (verifying && args.Length == 2 && Convert.FromBase64String(args[1]).Length > 0) watch += " " + args[1];
                var worker = new ProcessStartInfo(Process.GetCurrentProcess().MainModule.FileName, watch);
                worker.UseShellExecute = false;
                worker.CreateNoWindow = true;
                using (var process = Process.Start(worker)) {
                    var wait = Stopwatch.StartNew();
                    while (wait.ElapsedMilliseconds < 5000) {
                        bool running = false;
                        EventWaitHandle active;
                        if (EventWaitHandle.TryOpenExisting(EventName, out active)) {
                            using (active) {
                                running = !active.WaitOne(0);
                                if (running && (!verifying || File.Exists(ready))) {
                                    if (operation == "start-clean") RemovePrevious();
                                    return 0;
                                }
                            }
                        }
                        if (!running && process.HasExited) break;
                        Thread.Sleep(Interval);
                    }
                    if (!process.HasExited) process.Kill();
                }
                return SoftFailure();
            }
            int sunshine;
            if ((args.Length == 2 || args.Length == 3) && operation == "watch" && int.TryParse(args[1], out sunshine)) {
                string apps = args.Length == 3 ? ResolveAppsFile(sunshine, args[2]) : null;
                Watch(sunshine, apps);
                return 0;
            }
        } catch (Exception) {
            if (starting) return SoftFailure();
        }
        return 1;
    }

    private static bool Signal(string name) {
        try {
            EventWaitHandle signal;
            if (!EventWaitHandle.TryOpenExisting(name, out signal)) return false;
            using (signal) signal.Set();
            return true;
        } catch (UnauthorizedAccessException) { }
        catch (System.Security.SecurityException) { }
        return false;
    }

    private static string ResolveAppsFile(int sunshine, string encoded) {
        try {
            string path = Encoding.UTF8.GetString(Convert.FromBase64String(encoded));
            if (Path.IsPathRooted(path)) return path;
            IntPtr parent = OpenProcess(0x1000, false, sunshine); // PROCESS_QUERY_LIMITED_INFORMATION
            if (parent == IntPtr.Zero) return null;
            try {
                var image = new StringBuilder(32768);
                int length = image.Capacity;
                if (!QueryFullProcessImageName(parent, 0, image, ref length)) return null;
                return Path.GetFullPath(Path.Combine(Path.GetDirectoryName(image.ToString()), "config", path));
            } finally { CloseHandle(parent); }
        } catch (ArgumentException) { }
        catch (FormatException) { }
        catch (NotSupportedException) { }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
        catch (System.Security.SecurityException) { }
        return null;
    }

    private static void AwaitCleanup(string apps) {
        var wait = Stopwatch.StartNew();
        while (wait.ElapsedMilliseconds < 120000) {
            try {
                string config = File.ReadAllText(apps);
                if (config.TrimEnd().EndsWith("}", StringComparison.Ordinal) &&
                    config.IndexOf(" stop " + MigrationProof + "\"", StringComparison.Ordinal) >= 0 &&
                    config.Replace("\\\\", "\\").Replace('/', '\\')
                        .IndexOf(@"\@DIR@\cursor.exe", StringComparison.OrdinalIgnoreCase) < 0 && RemovePrevious()) return;
            } catch (IOException) { }
            catch (UnauthorizedAccessException) { return; }
            catch (System.Security.SecurityException) { return; }
            Thread.Sleep(500);
        }
    }

    private static bool RemovePrevious() {
        try {
            if (Signal(LegacyEvent)) return false;
            string folder = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData), "@DIR@");
            string ownFolder = Path.GetDirectoryName(Process.GetCurrentProcess().MainModule.FileName);
            if (!String.Equals(folder, ownFolder, StringComparison.OrdinalIgnoreCase) || IsRedirected(folder)) return false;
            string legacy = Path.Combine(folder, "cursor.exe");
            RemoveFile(legacy);
            if (File.Exists(legacy)) return false;
            if (!Directory.Exists(StatePath)) return true;
            if (IsRedirected(StatePath)) return false;
            bool removed = true;
            using (var auth = new HMACSHA256(Convert.FromBase64String("@KEY@"))) {
                foreach (string file in Directory.EnumerateFiles(StatePath)) {
                    if (IsLegacyMarker(Path.GetFileName(file), auth)) {
                        RemoveFile(file);
                        removed &= !File.Exists(file);
                    }
                }
            }
            return removed;
        } catch (IOException) { }
        catch (UnauthorizedAccessException) { }
        catch (System.Security.SecurityException) { }
        return false;
    }

    private static bool IsLegacyMarker(string name, HMACSHA256 auth) {
        if (String.Equals(name, LegacyReadyFile, StringComparison.OrdinalIgnoreCase)) return true;
        string extension = Path.GetExtension(name);
        int separator = name.LastIndexOf('_');
        if (separator < 0) return false;
        string body = name.Substring(0, separator);
        if (extension == ".setup" && body != "hub-cursor-v1-fault") {
            string[] parts = body.Split('-');
            ulong attempt;
            if (parts.Length != 5 || !body.StartsWith("hub-cursor-v1-", StringComparison.Ordinal) ||
                !UInt64.TryParse(parts[3], NumberStyles.None, CultureInfo.InvariantCulture, out attempt) ||
                (parts[4] != "ready" && parts[4] != "failed")) return false;
        } else if (extension == ".state") {
            string[] parts = body.Split('_');
            ulong time;
            if (parts.Length != 2 || !UInt64.TryParse(parts[0], NumberStyles.None, CultureInfo.InvariantCulture, out time) ||
                (parts[1] != "desktop" && parts[1] != "game" && parts[1] != "unknown")) return false;
        } else if (extension != ".setup") return false;
        string expected = BitConverter.ToString(auth.ComputeHash(Encoding.ASCII.GetBytes(body))).Replace("-", "");
        string signature = name.Substring(separator + 1, name.Length - separator - 1 - extension.Length);
        return String.Equals(signature, expected, StringComparison.OrdinalIgnoreCase);
    }

    private static bool IsRedirected(string path) {
        return (File.GetAttributes(path) & FileAttributes.ReparsePoint) != 0;
    }

    private static void RemoveFile(string path) {
        try { if (File.Exists(path) && !IsRedirected(path)) File.Delete(path); }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
    }

    private static int SoftFailure() {
        try { File.WriteAllBytes(Path.Combine(StatePath, FaultFile), new byte[0]); }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
        return 0;
    }

    private static void Watch(int sunshine, string apps) {
        var handoff = Stopwatch.StartNew();
        bool verified;
        while (true) {
            bool created;
            using (var signal = new EventWaitHandle(false, EventResetMode.ManualReset, EventName, out created)) {
                if (created) {
                    verified = ReportCursor(signal, sunshine);
                    break;
                }
                if (!signal.WaitOne(0) || handoff.ElapsedMilliseconds >= 4000) return;
            }
            Thread.Sleep(Interval);
        }
        if (verified && apps != null) AwaitCleanup(apps);
    }

    private static bool ReportCursor(EventWaitHandle signal, int sunshine) {
        string previousFile = null;
        bool verified = false;
        try {
            using (var auth = new HMACSHA256(Convert.FromBase64String("@KEY@"))) {
                string last = null, candidate = null;
                IntPtr lastWindow = IntPtr.Zero, candidateWindow = IntPtr.Zero;
                long sent = 0, nextParentCheck = 0;
                long nextLegacyCheck = 0;
                while (!signal.WaitOne(0)) {
                    long now = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
                    if (sunshine != 0 && now >= nextParentCheck) {
                        if (!IsSunshineRunning(sunshine)) break;
                        nextParentCheck = now + 1500;
                    }
                    // Sunshine launches detached hooks after the installer returns.
                    // Let any retained legacy worker exit as soon as the new one reports.
                    if (verified && now >= nextLegacyCheck) {
                        Signal(LegacyEvent);
                        nextLegacyCheck = now + 500;
                    }
                    IntPtr foreground;
                    string mode = Mode(out foreground);
                    bool confirmed = mode == candidate && (mode != "game" || foreground == candidateWindow);
                    bool changed = mode != last || (mode == "game" && foreground != lastWindow);
                    if (confirmed && (changed || now - sent >= 1500)) {
                        string data = "v2_" + now.ToString(CultureInfo.InvariantCulture) + "_" + mode;
                        string sig = BitConverter.ToString(auth.ComputeHash(Encoding.ASCII.GetBytes(data))).Replace("-", "");
                        string path = Path.Combine(StatePath, data + "_" + sig + ".state");
                        try {
                            File.WriteAllBytes(path, new byte[0]);
                            if (previousFile != null && previousFile != path) File.Delete(previousFile);
                            previousFile = path;
                            last = mode;
                            lastWindow = foreground;
                            sent = now;
                            string ready = Path.Combine(StatePath, ReadyFile);
                            if (mode != "unknown") {
                                if (!File.Exists(ready)) File.WriteAllBytes(ready, new byte[0]);
                                verified = true;
                            }
                        } catch (IOException) {
                            try { File.Delete(path); } catch (IOException) { }
                        }
                    }
                    candidate = mode;
                    candidateWindow = foreground;
                    if (signal.WaitOne(Interval)) break;
                }
            }
        } finally {
            if (previousFile != null) {
                try { File.Delete(previousFile); }
                catch (IOException) { }
                catch (UnauthorizedAccessException) { }
            }
        }
        return verified;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct ProcessEntry {
        public uint size, usage, id;
        public UIntPtr heap;
        public uint module, threads, parent;
        public int priority;
        public uint flags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string executable;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr CreateToolhelp32Snapshot(uint flags, uint processId);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, EntryPoint = "Process32FirstW")]
    private static extern bool Process32First(IntPtr snapshot, ref ProcessEntry entry);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, EntryPoint = "Process32NextW")]
    private static extern bool Process32Next(IntPtr snapshot, ref ProcessEntry entry);
    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);

    [DllImport("kernel32.dll")]
    private static extern bool FreeConsole();

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr OpenProcess(uint access, bool inherit, int processId);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool QueryFullProcessImageName(IntPtr process, int flags, StringBuilder image, ref int length);

    private static int SunshineParent() {
        IntPtr snapshot = CreateToolhelp32Snapshot(2, 0);
        if (snapshot == new IntPtr(-1)) return 0;
        try {
            uint current = (uint)Process.GetCurrentProcess().Id;
            // In the first session, Windows PowerShell starts this launcher.
            for (int depth = 0; depth < 3; depth++) {
                var entry = new ProcessEntry { size = (uint)Marshal.SizeOf(typeof(ProcessEntry)) };
                if (!Process32First(snapshot, ref entry)) break;
                do {
                    if (entry.id != current) continue;
                    if (String.Equals(entry.executable, "sunshine.exe", StringComparison.OrdinalIgnoreCase))
                        return (int)current;
                    current = entry.parent;
                    break;
                } while (Process32Next(snapshot, ref entry));
            }
            return 0;
        } finally { CloseHandle(snapshot); }
    }

    private static bool IsSunshineRunning(int id) {
        try {
            using (var owner = Process.GetProcessById(id))
                return String.Equals(owner.ProcessName, "sunshine", StringComparison.OrdinalIgnoreCase);
        } catch (ArgumentException) { return false; }
        catch (InvalidOperationException) { return false; }
        catch (System.ComponentModel.Win32Exception) { return true; }
    }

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
