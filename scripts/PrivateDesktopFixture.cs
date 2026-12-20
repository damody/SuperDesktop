using System;
using System.Collections;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

// Runs the test window on a private desktop without switching the user's desktop.
public sealed class SuperDesktopPrivatePreview : IDisposable
{
    private const uint GenericAll = 0x10000000;
    private const uint CreateUnicodeEnvironment = 0x00000400;
    private const uint CreateNoWindow = 0x08000000;
    private const uint WaitTimeout = 258;

    private IntPtr desktop;
    private IntPtr process;
    private string desktopName;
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

    [StructLayout(LayoutKind.Sequential)]
    private struct ScreenPoint
    {
        public int X, Y;
    }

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
    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(IntPtr window, uint attribute, ref int value, uint size);
    [DllImport("dwmapi.dll")]
    private static extern int DwmGetWindowAttribute(IntPtr window, uint attribute, out int value, uint size);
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
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool ShowWindowAsync(IntPtr window, int command);
    [DllImport("user32.dll")]
    private static extern bool IsIconic(IntPtr window);
    [DllImport("user32.dll")]
    private static extern bool IsZoomed(IntPtr window);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool GetWindowRect(IntPtr window, out Rect rectangle);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool GetClientRect(IntPtr window, out Rect rectangle);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool ScreenToClient(IntPtr window, ref ScreenPoint point);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool ClientToScreen(IntPtr window, ref ScreenPoint point);
    [DllImport("user32.dll")]
    private static extern IntPtr SetThreadDpiAwarenessContext(IntPtr value);
    [DllImport("user32.dll")]
    private static extern bool PeekMessage(out Message message, IntPtr window, uint minimum, uint maximum, uint remove);
    [DllImport("user32.dll")]
    private static extern IntPtr DispatchMessage(in Message message);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr FindWindow(string className, string title);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr LoadIcon(IntPtr instance, IntPtr identifier);
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern bool Shell_NotifyIcon(uint operation, ref NotifyIconData data);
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
        return StartWithArguments(exe, cwd, "--verification-capture-ms " + captureMs, overrides);
    }

    public static SuperDesktopPrivatePreview StartWithArguments(
        string exe, string cwd, string arguments, Dictionary<string, string> overrides)
    {
        var preview = new SuperDesktopPrivatePreview();
        Exception failure = null;
        // CreateDesktop changes the calling thread's assigned desktop.
        var worker = new Thread(() =>
        {
            try { preview.Launch(exe, cwd, arguments, overrides); }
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

    private void Launch(string exe, string cwd, string arguments, Dictionary<string, string> overrides)
    {
        desktopName = "SuperDesktopPreview-" + Guid.NewGuid().ToString("N");
        desktop = CreateDesktop(desktopName, IntPtr.Zero, IntPtr.Zero, 0, GenericAll, IntPtr.Zero);
        if (desktop == IntPtr.Zero) throw new Win32Exception();
        var started = LaunchOnDesktop(exe, cwd, arguments, overrides);
        process = started.Process;
        Id = started.ProcessId;
        CloseHandle(started.Thread);
    }

    public Process StartAdditionalApplication(string exe, string cwd, Dictionary<string, string> overrides)
    {
        if (desktop == IntPtr.Zero) throw new InvalidOperationException("The private desktop is not available.");
        var started = LaunchOnDesktop(exe, cwd, "", overrides, CreateNoWindow);
        try
        {
            var application = Process.GetProcessById(started.ProcessId);
            // Hold an open handle for the lifetime of the fixture Process object.
            _ = application.Handle;
            return application;
        }
        finally
        {
            CloseHandle(started.Thread);
            CloseHandle(started.Process);
        }
    }

    private ProcessInfo LaunchOnDesktop(string exe, string cwd, string arguments, Dictionary<string, string> overrides, uint flags = 0)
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

        try
        {
            var startup = new StartupInfo { Size = Marshal.SizeOf<StartupInfo>(), Desktop = desktopName };
            var command = new StringBuilder("\"" + exe + "\" " + arguments);
            if (!CreateProcess(exe, command, IntPtr.Zero, IntPtr.Zero, false,
                CreateUnicodeEnvironment | flags, environment, cwd, ref startup, out var started))
                throw new Win32Exception();
            return started;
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

    [StructLayout(LayoutKind.Sequential)]
    public struct Rect
    {
        public int Left, Top, Right, Bottom;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Message
    {
        public IntPtr Window;
        public uint Code;
        public UIntPtr WParam;
        public IntPtr LParam;
        public uint Time;
        public int X, Y;
        public uint Private;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct NotifyIconData
    {
        public uint Size;
        public IntPtr Window;
        public uint IconId, Flags, CallbackMessage;
        public IntPtr Icon;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Tooltip;
        public uint State, StateMask;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string Info;
        public uint Version;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string InfoTitle;
        public uint InfoFlags;
        public Guid Guid;
        public IntPtr BalloonIcon;
    }

    public sealed class TaskWindow : IDisposable
    {
        private readonly ManualResetEventSlim stop = new ManualResetEventSlim();
        private readonly IntPtr desktop;
        private readonly Thread owner;
        private IntPtr window;

        internal TaskWindow(IntPtr desktop)
        {
            this.desktop = desktop;
            using (var ready = new ManualResetEventSlim())
            {
                Exception failure = null;
                owner = new Thread(() =>
                {
                    try
                    {
                        const uint NoActivate = 0x08000000;
                        const uint VisibleOverlappedWindow = 0x10CF0000;
                        if (!SetThreadDesktop(desktop)) throw new Win32Exception();
                        if (SetThreadDpiAwarenessContext(new IntPtr(-4)) == IntPtr.Zero)
                            throw new Win32Exception();
                        window = CreateWindowEx(NoActivate, "STATIC", "SuperDesktop task activation fixture",
                            VisibleOverlappedWindow, 128, 144, 380, 270, IntPtr.Zero, IntPtr.Zero,
                            IntPtr.Zero, IntPtr.Zero);
                        if (window == IntPtr.Zero) throw new Win32Exception();
                    }
                    catch (Exception error) { failure = error; }
                    finally { ready.Set(); }
                    if (failure != null) return;
                    while (!stop.Wait(8))
                    {
                        while (PeekMessage(out var message, window, 0, 0, 1))
                            DispatchMessage(in message);
                    }
                    DestroyWindow(window);
                });
                owner.IsBackground = true;
                owner.Start();
                ready.Wait();
                if (failure != null)
                {
                    owner.Join();
                    stop.Dispose();
                    throw failure;
                }
            }
        }

        public string Identity
        {
            get
            {
                if (GetWindowThreadProcessId(window, out int pid) == 0) throw new Win32Exception();
                return string.Format("win:{0}:{1:X}", pid, window.ToInt64());
            }
        }

        public bool IsMinimized { get { return IsIconic(window); } }
        public bool IsMaximized { get { return IsZoomed(window); } }
        internal IntPtr Handle { get { return window; } }

        public int[] Bounds()
        {
            IntPtr previous = SetThreadDpiAwarenessContext(new IntPtr(-4));
            try
            {
                if (!GetWindowRect(window, out var rectangle)) throw new Win32Exception();
                return new[] { rectangle.Left, rectangle.Top, rectangle.Right, rectangle.Bottom };
            }
            finally
            {
                if (previous != IntPtr.Zero) SetThreadDpiAwarenessContext(previous);
            }
        }

        public void Minimize() { ChangeDisplayState(6); }
        public void Maximize() { ChangeDisplayState(3); }

        public void SetCloaked(bool cloaked)
        {
            Exception failure = null;
            var worker = new Thread(() =>
            {
                try
                {
                    if (!SetThreadDesktop(desktop)) throw new Win32Exception();
                    const uint DwmwaCloak = 13;
                    const uint DwmwaCloaked = 14;
                    int value = cloaked ? 1 : 0;
                    Marshal.ThrowExceptionForHR(DwmSetWindowAttribute(window, DwmwaCloak, ref value, sizeof(int)));
                    Marshal.ThrowExceptionForHR(DwmGetWindowAttribute(window, DwmwaCloaked, out int observed, sizeof(int)));
                    if ((observed != 0) != cloaked) throw new InvalidOperationException("DWM did not update the fixture cloak state.");
                }
                catch (Exception error) { failure = error; }
            });
            worker.Start();
            worker.Join();
            if (failure != null) throw failure;
        }

        private void ChangeDisplayState(int command)
        {
            if (!ShowWindowAsync(window, command)) throw new Win32Exception();
        }

        public void EmitChildWindowNameEvents(int count, int intervalMs)
        {
            Exception failure = null;
            var worker = new Thread(() =>
            {
                IntPtr child = IntPtr.Zero;
                try
                {
                    if (!SetThreadDesktop(desktop)) throw new Win32Exception();
                    const uint ChildStyle = 0x40000000;
                    const uint ObjectNameChange = 0x800C;
                    child = CreateWindowEx(0, "STATIC", "Native control fixture", ChildStyle,
                        0, 0, 1, 1, window, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero);
                    if (child == IntPtr.Zero) throw new Win32Exception();
                    for (int eventIndex = 0; eventIndex < count; eventIndex++)
                    {
                        NotifyWinEvent(ObjectNameChange, child, 0, 0);
                        Thread.Sleep(intervalMs);
                    }
                }
                catch (Exception error) { failure = error; }
                finally { if (child != IntPtr.Zero) DestroyWindow(child); }
            });
            worker.Start();
            worker.Join();
            if (failure != null) throw failure;
        }

        public void Dispose()
        {
            stop.Set();
            if (!owner.Join(3000)) throw new TimeoutException("The private task window did not stop.");
            stop.Dispose();
        }
    }

    public TaskWindow CreateTaskWindow() { return new TaskWindow(desktop); }

    [DllImport("user32.dll")]
    private static extern void NotifyWinEvent(uint eventId, IntPtr hwnd, int objectId, int childId);

    public bool ChangeTrayIcon(TaskWindow fixture, int expectedHostPid, bool add)
    {
        return ChangeTrayIcon(fixture, expectedHostPid, add, 1);
    }

    public bool ChangeTrayIcon(TaskWindow fixture, int expectedHostPid, bool add, uint iconId)
    {
        bool accepted = false;
        Exception failure = null;
        var worker = new Thread(() =>
        {
            try
            {
                if (!SetThreadDesktop(desktop)) throw new Win32Exception();
                var tray = FindWindow("Shell_TrayWnd", null);
                if (tray == IntPtr.Zero || GetWindowThreadProcessId(tray, out int pid) == 0 || pid != expectedHostPid)
                    return;
                var data = new NotifyIconData
                {
                    Size = (uint)Marshal.SizeOf<NotifyIconData>(),
                    Window = fixture.Handle,
                    IconId = iconId,
                    Flags = 7, // NIF_MESSAGE | NIF_ICON | NIF_TIP
                    CallbackMessage = 0x8025,
                    Icon = LoadIcon(IntPtr.Zero, new IntPtr(32512)), // Shared application icon.
                    Tooltip = "SuperDesktop isolated notification fixture"
                };
                accepted = Shell_NotifyIcon(add ? 0u : 2u, ref data);
            }
            catch (Exception error) { failure = error; }
        });
        worker.Start();
        worker.Join();
        if (failure != null) throw failure;
        return accepted;
    }

    public long ClickStart() { return ClickTaskbar(22); }

    public long PostAutomaticResume()
    {
        const uint PowerBroadcast = 0x0218;
        const int AutomaticResume = 18;
        var taskbar = TaskbarHandle();
        long postedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        if (!PostMessage(taskbar, PowerBroadcast, new IntPtr(AutomaticResume), IntPtr.Zero))
            throw new Win32Exception();
        return postedAt;
    }

    public long PostTaskbarThemeChange()
    {
        const uint ThemeChanged = 0x031A;
        var taskbar = TaskbarHandle();
        long postedAt = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        if (!PostMessage(taskbar, ThemeChanged, IntPtr.Zero, IntPtr.Zero))
            throw new Win32Exception();
        return postedAt;
    }

    // The launcher fixture uses a left-aligned taskbar with the Search icon shown.
    public long ClickSearch() { return ClickTaskbar(66); }

    // The task fixture hides Search and Task View, leaving the first task at x=44.
    public long ClickFirstTask() { return ClickTaskbar(66); }

    public void OpenTaskbarContext()
    {
        IntPtr taskbar = TaskbarHandle();
        if (!GetClientRect(taskbar, out Rect bounds)) throw new Win32Exception();
        PostMouseClick(taskbar, bounds.Right / 2, bounds.Bottom / 2, true);
    }

    public IntPtr[] VisibleOwnedWindows()
    {
        var windows = new List<IntPtr>();
        if (!EnumDesktopWindows(desktop, (window, _) =>
        {
            GetWindowThreadProcessId(window, out int owner);
            if (owner == Id && IsWindowVisible(window)) windows.Add(window);
            return true;
        }, IntPtr.Zero))
        {
            int error = Marshal.GetLastWin32Error();
            if (error != 0) throw new Win32Exception(error);
        }
        return windows.ToArray();
    }

    public void ClickOwnedWindowAt(IntPtr window, int screenX, int screenY)
    {
        if (GetWindowThreadProcessId(window, out int owner) == 0 || owner != Id)
            throw new InvalidOperationException("The private preview no longer owns the selected window.");
        ScreenPoint position = ClientPoint(window, screenX, screenY);
        PostMouseClick(window, position.X, position.Y, false);
    }

    public IntPtr StartMenuHandle()
    {
        IntPtr start = ApplicationWindowHandle(Id);
        if (start == IntPtr.Zero) throw new InvalidOperationException("Expected one private Start menu.");
        return start;
    }

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);

    [DllImport("user32.dll")]
    private static extern IntPtr GetWindow(IntPtr window, uint command);

    public void RaiseApplicationWithoutActivation(int processId, int otherProcessId)
    {
        const uint NoSizeMoveOrActivation = 0x0013;
        const uint NextWindow = 2;
        IntPtr window = ApplicationWindowHandle(processId);
        IntPtr other = ApplicationWindowHandle(otherProcessId);
        if (window == IntPtr.Zero || other == IntPtr.Zero || window == other)
            throw new InvalidOperationException("Expected two private application windows.");
        if (!SetWindowPos(window, IntPtr.Zero, 0, 0, 0, 0, NoSizeMoveOrActivation))
            throw new Win32Exception();
        IntPtr current = window;
        for (int index = 0; index < 256 && current != IntPtr.Zero; index++)
        {
            current = GetWindow(current, NextWindow);
            if (current == other) return;
        }
        throw new InvalidOperationException("The competing window was not ahead of the target in desktop Z order.");
    }

    public Rect StartMenuWindowBounds()
    {
        IntPtr window = StartMenuHandle();
        IntPtr previous = SetThreadDpiAwarenessContext(new IntPtr(-4));
        try
        {
            if (!GetWindowRect(window, out Rect bounds)) throw new Win32Exception();
            return bounds;
        }
        finally
        {
            if (previous != IntPtr.Zero) SetThreadDpiAwarenessContext(previous);
        }
    }

    public void ResizeStartMenu(int width, int height)
    {
        const uint NoMoveZOrderOrActivation = 0x0016;
        IntPtr window = StartMenuHandle();
        IntPtr previous = SetThreadDpiAwarenessContext(new IntPtr(-4));
        try
        {
            if (!SetWindowPos(window, IntPtr.Zero, 0, 0, width, height, NoMoveZOrderOrActivation))
                throw new Win32Exception();
        }
        finally
        {
            if (previous != IntPtr.Zero) SetThreadDpiAwarenessContext(previous);
        }
    }

    public IntPtr ApplicationWindowHandle(int processId)
    {
        IntPtr result = IntPtr.Zero;
        int candidates = 0;
        if (!EnumDesktopWindows(desktop, (window, _) =>
        {
            GetWindowThreadProcessId(window, out int owner);
            if (owner == processId && IsWindowVisible(window) && GetClientRect(window, out Rect rect)
                && rect.Right >= 320 && rect.Bottom >= 320)
            {
                result = window;
                candidates++;
            }
            return true;
        }, IntPtr.Zero))
        {
            int error = Marshal.GetLastWin32Error();
            if (error != 0) throw new Win32Exception(error);
        }
        if (candidates > 1) throw new InvalidOperationException("Expected one private application window.");
        return result;
    }

    public void ClickStartMenuAt(int screenX, int screenY, bool right)
    {
        IntPtr start = StartMenuHandle();
        ScreenPoint position = ClientPoint(start, screenX, screenY);
        PostMouseClick(start, position.X, position.Y, right);
    }

    public void TypeStartText(string text)
    {
        const uint Char = 0x0102;
        IntPtr window = StartMenuHandle();
        foreach (char unit in text)
        {
            if (!PostMessage(window, Char, new IntPtr(unit), new IntPtr(1)))
                throw new Win32Exception();
        }
    }

    public void PressStartBackspace() { PressStartEditingKey(0x08); }

    public void PressStartEditingKey(int virtualKey)
    {
        const uint KeyDown = 0x0100, KeyUp = 0x0101;
        int scanCode = virtualKey switch
        {
            0x08 => 0x0E, // Backspace
            0x23 => 0x4F, // End
            0x24 => 0x47, // Home
            0x25 => 0x4B, // Left
            0x27 => 0x4D, // Right
            0x2E => 0x53, // Delete
            _ => throw new ArgumentOutOfRangeException(nameof(virtualKey)),
        };
        int keyData = 1 | (scanCode << 16) | (virtualKey == 0x08 ? 0 : (1 << 24));
        var key = new IntPtr(virtualKey);
        IntPtr window = StartMenuHandle();
        if (!PostMessage(window, KeyDown, key, new IntPtr(keyData)) ||
            !PostMessage(window, KeyUp, key, new IntPtr(keyData | unchecked((int)0xC0000000))))
            throw new Win32Exception();
    }

    public Rect StartMenuClientBounds()
    {
        return WindowClientBounds(StartMenuHandle());
    }

    public Rect TaskbarClientBounds()
    {
        return WindowClientBounds(TaskbarHandle());
    }

    private static Rect WindowClientBounds(IntPtr window)
    {
        IntPtr previous = SetThreadDpiAwarenessContext(new IntPtr(-4));
        try
        {
            var origin = new ScreenPoint();
            if (!GetClientRect(window, out Rect bounds) || !ClientToScreen(window, ref origin))
                throw new Win32Exception();
            return new Rect {
                Left = origin.X, Top = origin.Y,
                Right = origin.X + bounds.Right, Bottom = origin.Y + bounds.Bottom
            };
        }
        finally
        {
            if (previous != IntPtr.Zero) SetThreadDpiAwarenessContext(previous);
        }
    }

    public void ScrollStartMenuAt(int screenX, int screenY, int wheelDelta)
    {
        ScrollOwnedWindowAt(StartMenuHandle(), screenX, screenY, wheelDelta);
    }

    public void ScrollOwnedWindowAt(IntPtr window, int screenX, int screenY, int wheelDelta)
    {
        const uint MouseWheel = 0x020a;
        if (GetWindowThreadProcessId(window, out int owner) == 0 || owner != Id)
            throw new InvalidOperationException("The private preview no longer owns the selected window.");
        var position = new IntPtr((screenY << 16) | (screenX & 0xffff));
        var amount = new IntPtr((wheelDelta & 0xffff) << 16);
        if (!PostMessage(window, MouseWheel, amount, position))
            throw new Win32Exception();
    }

    private static ScreenPoint ClientPoint(IntPtr window, int screenX, int screenY)
    {
        var position = new ScreenPoint { X = screenX, Y = screenY };
        IntPtr previous = SetThreadDpiAwarenessContext(new IntPtr(-4));
        try
        {
            if (!ScreenToClient(window, ref position)) throw new Win32Exception();
        }
        finally
        {
            if (previous != IntPtr.Zero) SetThreadDpiAwarenessContext(previous);
        }
        return position;
    }

    private long ClickTaskbar(int xDip)
    {
        return PostClick(TaskbarHandle(), xDip, 22, false);
    }

    public void DragTaskbarPinAt(int sourceX, int sourceY, int targetX, int targetY)
    {
        DragLeft(TaskbarHandle(), sourceX, sourceY, targetX, targetY);
    }

    public void DragStartScrollbarAt(int x, int sourceY, int targetY)
    {
        DragLeft(StartMenuHandle(), x, sourceY, x, targetY);
    }

    public uint StartMenuDpi() { return GetDpiForWindow(StartMenuHandle()); }

    private static void DragLeft(IntPtr window, int sourceX, int sourceY, int targetX, int targetY)
    {
        ScreenPoint source = ClientPoint(window, sourceX, sourceY);
        ScreenPoint target = ClientPoint(window, targetX, targetY);
        IntPtr Position(int step)
        {
            int x = source.X + (target.X - source.X) * step / 8;
            int y = source.Y + (target.Y - source.Y) * step / 8;
            return new IntPtr((y << 16) | (x & 0xffff));
        }
        const uint MouseMove = 0x0200, LeftDown = 0x0201, LeftUp = 0x0202;
        if (!PostMessage(window, MouseMove, IntPtr.Zero, Position(0))
            || !PostMessage(window, LeftDown, new IntPtr(1), Position(0)))
            throw new Win32Exception();
        for (int step = 1; step <= 8; step++)
        {
            Thread.Sleep(20);
            if (!PostMessage(window, MouseMove, new IntPtr(1), Position(step)))
                throw new Win32Exception();
        }
        Thread.Sleep(30);
        if (!PostMessage(window, LeftUp, IntPtr.Zero, Position(8)))
            throw new Win32Exception();
    }

    public IntPtr TaskbarHandle()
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

        return taskbar;
    }

    private long PostClick(IntPtr window, int xDip, int yDip, bool right)
    {
        uint dpi = GetDpiForWindow(window);
        if (dpi == 0 || GetWindowThreadProcessId(window, out int processId) == 0 || processId != Id)
            throw new InvalidOperationException("The private window is no longer available.");
        int x = (int)Math.Round(xDip * dpi / 96.0);
        int y = (int)Math.Round(yDip * dpi / 96.0);
        return PostMouseClick(window, x, y, right);
    }

    private static long PostMouseClick(IntPtr window, int x, int y, bool right)
    {
        IntPtr position = new IntPtr((y << 16) | x);
        const uint MouseMove = 0x0200, LeftButtonDown = 0x0201, LeftButtonUp = 0x0202,
            RightButtonDown = 0x0204, RightButtonUp = 0x0205;
        if (!PostMessage(window, MouseMove, IntPtr.Zero, position)
            || !PostMessage(window, right ? RightButtonDown : LeftButtonDown, new IntPtr(right ? 2 : 1), position))
            throw new Win32Exception();
        long released = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        if (!PostMessage(window, right ? RightButtonUp : LeftButtonUp, IntPtr.Zero, position))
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
