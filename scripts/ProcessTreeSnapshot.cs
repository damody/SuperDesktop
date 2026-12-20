using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class DesktopMeasurementProcessTree
{
    private const uint SnapProcess = 0x00000002;
    private const int NoMoreFiles = 18;

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct ProcessEntry
    {
        public uint Size, Usage, ProcessId;
        public UIntPtr DefaultHeapId;
        public uint ModuleId, Threads, ParentProcessId;
        public int BasePriority;
        public uint Flags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)]
        public string ExecutableName;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern SafeFileHandle CreateToolhelp32Snapshot(uint flags, uint processId);
    [DllImport("kernel32.dll", ExactSpelling = true, SetLastError = true)]
    private static extern bool Process32FirstW(SafeFileHandle snapshot, ref ProcessEntry entry);
    [DllImport("kernel32.dll", ExactSpelling = true, SetLastError = true)]
    private static extern bool Process32NextW(SafeFileHandle snapshot, ref ProcessEntry entry);

    public static Dictionary<int, List<int>> ReadChildren()
    {
        using var snapshot = CreateToolhelp32Snapshot(SnapProcess, 0);
        if (snapshot.IsInvalid) throw new Win32Exception();

        var children = new Dictionary<int, List<int>>();
        var entry = new ProcessEntry { Size = (uint)Marshal.SizeOf<ProcessEntry>() };
        if (Process32FirstW(snapshot, ref entry))
        {
            do
            {
                var parent = (int)entry.ParentProcessId;
                if (!children.TryGetValue(parent, out var list))
                {
                    list = new List<int>();
                    children.Add(parent, list);
                }
                list.Add((int)entry.ProcessId);
            } while (Process32NextW(snapshot, ref entry));
        }
        var error = Marshal.GetLastWin32Error();
        if (error != NoMoreFiles) throw new Win32Exception(error);
        return children;
    }
}
