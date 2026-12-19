using System;
using System.Collections;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

// Runs the test window on a private desktop without switching the user's desktop.
public static class SuperDesktopPlacementFixture
{
    private const uint GenericAll = 0x10000000;
    private const uint CreateUnicodeEnvironment = 0x00000400;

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

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateDesktop(string name, IntPtr device, IntPtr mode, int flags, uint access, IntPtr security);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr GetThreadDesktop(uint threadId);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool SetThreadDesktop(IntPtr desktop);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("kernel32.dll")]
    private static extern uint GetCurrentThreadId();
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

    public static uint Run(string exe, string cwd, Dictionary<string, string> overrides)
    {
        uint result = 1;
        Exception failure = null;
        var worker = new Thread(() =>
        {
            try { result = RunOnPrivateDesktop(exe, cwd, overrides); }
            catch (Exception error) { failure = error; }
        });
        worker.Start();
        worker.Join();
        if (failure != null) throw failure;
        return result;
    }

    private static uint RunOnPrivateDesktop(string exe, string cwd, Dictionary<string, string> overrides)
    {
        var variables = new SortedDictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        foreach (DictionaryEntry variable in Environment.GetEnvironmentVariables())
            variables[(string)variable.Key] = (string)variable.Value;
        foreach (var variable in overrides)
        {
            if (variable.Value == null) variables.Remove(variable.Key);
            else variables[variable.Key] = variable.Value;
        }

        var block = new StringBuilder();
        foreach (var variable in variables)
            block.Append(variable.Key).Append('=').Append(variable.Value).Append('\0');
        var environment = Marshal.StringToHGlobalUni(block.ToString());

        string name = "SuperDesktopPlacement-" + Guid.NewGuid().ToString("N");
        IntPtr original = GetThreadDesktop(GetCurrentThreadId());
        try
        {
            if (original == IntPtr.Zero) throw new Win32Exception();
            IntPtr desktop = CreateDesktop(name, IntPtr.Zero, IntPtr.Zero, 0, GenericAll, IntPtr.Zero);
            if (desktop == IntPtr.Zero) throw new Win32Exception();
            try
            {
                var startup = new StartupInfo { Size = Marshal.SizeOf<StartupInfo>(), Desktop = name };
                var command = new StringBuilder("\"" + exe + "\" --verification-capture-ms 12000");
                if (!CreateProcess(exe, command, IntPtr.Zero, IntPtr.Zero, false,
                    CreateUnicodeEnvironment, environment, cwd, ref startup, out var process))
                    throw new Win32Exception();
                CloseHandle(process.Thread);
                try
                {
                    if (WaitForSingleObject(process.Process, 23000) != 0)
                    {
                        TerminateProcess(process.Process, 1);
                        WaitForSingleObject(process.Process, 3000);
                        throw new TimeoutException("The isolated placement preview did not exit.");
                    }
                    if (!GetExitCodeProcess(process.Process, out uint result)) throw new Win32Exception();
                    return result;
                }
                finally { CloseHandle(process.Process); }
            }
            finally
            {
                if (!SetThreadDesktop(original) || !CloseDesktop(desktop)) throw new Win32Exception();
            }
        }
        finally { Marshal.FreeHGlobal(environment); }
    }
}
