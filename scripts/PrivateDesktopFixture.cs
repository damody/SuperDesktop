using System;
using System.Collections;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

// Runs the test window on a private desktop without switching the user's desktop.
public sealed class SuperDesktopPrivatePreview : IDisposable
{
    private const uint GenericAll = 0x10000000;
    private const uint CreateUnicodeEnvironment = 0x00000400;
    private const uint WaitTimeout = 258;

    private IntPtr desktop;
    private IntPtr process;
    public int Id { get; private set; }

    private SuperDesktopPrivatePreview() {}

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct StartupInfo
    {
        public int Size;
        public string Reserved, Desktop, Title;
        public int X, Y, Width, Height, Columns, Rows, Fill, Flags;
        public short Show, ReservedSize;
        public IntPtr ReservedData, Input, Output, Error;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInfo
    {
        public IntPtr Process, Thread;
        public int ProcessId, ThreadId;
    }

    private delegate bool EnumWindowCallback(IntPtr window, IntPtr parameter);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateDesktop(string name, IntPtr device, IntPtr mode, int flags, uint access, IntPtr security);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool SetThreadDesktop(IntPtr desktop);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateWindowEx(uint extendedStyle, string className, string title,
        uint style, int x, int y, int width, int height, IntPtr parent, IntPtr menu,
        IntPtr instance, IntPtr parameter);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool DestroyWindow(IntPtr window);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool EnumDesktopWindows(IntPtr desktop, EnumWindowCallback callback, IntPtr parameter);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern uint GetWindowThreadProcessId(IntPtr window, out int processId);
    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetWindowLong(IntPtr window, int index);
    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr window);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool PostMessage(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateProcess(string exe, StringBuilder command, IntPtr procAttrs, IntPtr threadAttrs,
        bool inherit, uint flags, IntPtr env, string cwd, ref StartupInfo startup, out ProcessInfo process);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetExitCodeProcess(IntPtr handle, out uint exitCode);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(IntPtr handle, uint timeout);
    [DllImport("kernel32.dll")]
    private static extern bool TerminateProcess(IntPtr handle, uint exitCode);
    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);

    public static SuperDesktopPrivatePreview Start(
        string exe, string cwd, int captureMs, Dictionary<string, string> overrides)
    {
        var preview = new SuperDesktopPrivatePreview();
        Exception failure = null;
        // CreateDesktop changes the calling thread's assigned desktop.
        var worker = new Thread(() =>
        {
            try { preview.Launch(exe, cwd, captureMs, overrides); }
            catch (Exception error) { failure = error; }
        });
        worker.Start();
        worker.Join();
        if (failure != null)
        {
            preview.Dispose();
            throw failure;
        }
        return preview;
    }

    private void Launch(string exe, string cwd, int captureMs, Dictionary<string, string> overrides)
    {
        var variables = new SortedDictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        foreach (DictionaryEntry variable in Environment.GetEnvironmentVariables())
            variables[(string)variable.Key] = (string)variable.Value;
        foreach (var variable in overrides)
        {
            if (string.IsNullOrEmpty(variable.Value)) variables.Remove(variable.Key);
            else variables[variable.Key] = variable.Value;
        }

        var block = new StringBuilder();
        foreach (var variable in variables)
            block.Append(variable.Key).Append('=').Append(variable.Value).Append('\0');
        var environment = Marshal.StringToHGlobalUni(block.ToString());

        string name = "SuperDesktopPreview-" + Guid.NewGuid().ToString("N");
        try
        {
            desktop = CreateDesktop(name, IntPtr.Zero, IntPtr.Zero, 0, GenericAll, IntPtr.Zero);
            if (desktop == IntPtr.Zero) throw new Win32Exception();
            var startup = new StartupInfo { Size = Marshal.SizeOf<StartupInfo>(), Desktop = name };
            var command = new StringBuilder("\"" + exe + "\" --verification-capture-ms " + captureMs);
            if (!CreateProcess(exe, command, IntPtr.Zero, IntPtr.Zero, false,
                CreateUnicodeEnvironment, environment, cwd, ref startup, out var started))
                throw new Win32Exception();
            process = started.Process;
            Id = started.ProcessId;
            CloseHandle(started.Thread);
        }
        finally { Marshal.FreeHGlobal(environment); }
    }

    public bool WaitForExit(int milliseconds)
    {
        uint wait = WaitForSingleObject(process, checked((uint)milliseconds));
        if (wait == 0) return true;
        if (wait == WaitTimeout) return false;
        throw new Win32Exception();
    }

    public uint ExitCode
    {
        get
        {
            if (!GetExitCodeProcess(process, out uint result)) throw new Win32Exception();
            return result;
        }
    }

    public void ShowFixtureWindow(int milliseconds)
    {
        Exception failure = null;
        var worker = new Thread(() =>
        {
            try
            {
                const uint NoActivate = 0x08000000;
                const uint VisibleOverlappedWindow = 0x10CF0000;
                if (!SetThreadDesktop(desktop)) throw new Win32Exception();
                var window = CreateWindowEx(NoActivate, "STATIC", "SuperDesktop taskbar refresh fixture",
                    VisibleOverlappedWindow, 80, 80, 320, 180, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero);
                if (window == IntPtr.Zero) throw new Win32Exception();
                Thread.Sleep(milliseconds);
                if (!DestroyWindow(window)) throw new Win32Exception();
            }
            catch (Exception error) { failure = error; }
        });
        worker.Start();
        worker.Join();
        if (failure != null) throw failure;
    }

    public long ClickStart()
    {
        const int ExtendedStyle = -20;
        const int TaskbarStyle = 0x08000088; // WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST
        IntPtr taskbar = IntPtr.Zero;
        int candidates = 0;
        if (!EnumDesktopWindows(desktop, (window, _) =>
        {
            GetWindowThreadProcessId(window, out int owner);
            if (owner == Id && IsWindowVisible(window)
                && (GetWindowLong(window, ExtendedStyle) & TaskbarStyle) == TaskbarStyle)
            {
                taskbar = window;
                candidates++;
            }
            return true;
        }, IntPtr.Zero))
            throw new Win32Exception();
        if (candidates != 1) throw new InvalidOperationException("Expected exactly one private taskbar.");

        uint dpi = GetDpiForWindow(taskbar);
        if (dpi == 0 || GetWindowThreadProcessId(taskbar, out int processId) == 0 || processId != Id)
            throw new InvalidOperationException("The private taskbar is no longer available.");
        // The fixture uses left alignment and the center of the 44-DIP Start button.
        int x = (int)Math.Round(22 * dpi / 96.0);
        int y = (int)Math.Round(22 * dpi / 96.0);
        IntPtr position = new IntPtr((y << 16) | x);
        const uint MouseMove = 0x0200, LeftButtonDown = 0x0201, LeftButtonUp = 0x0202;
        if (!PostMessage(taskbar, MouseMove, IntPtr.Zero, position)
            || !PostMessage(taskbar, LeftButtonDown, new IntPtr(1), position))
            throw new Win32Exception();
        long released = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        if (!PostMessage(taskbar, LeftButtonUp, IntPtr.Zero, position))
            throw new Win32Exception();
        return released;
    }

    public void Dispose()
    {
        try
        {
            if (process != IntPtr.Zero)
            {
                if (!WaitForExit(0))
                {
                    if (!TerminateProcess(process, 1) && !WaitForExit(0)) throw new Win32Exception();
                    if (!WaitForExit(3000)) throw new TimeoutException("The private preview did not stop.");
                }
            }
        }
        finally
        {
            if (process != IntPtr.Zero)
            {
                CloseHandle(process);
                process = IntPtr.Zero;
            }
            if (desktop != IntPtr.Zero)
            {
                if (!CloseDesktop(desktop)) throw new Win32Exception();
                desktop = IntPtr.Zero;
            }
        }
    }
}
