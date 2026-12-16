# @author kongweiguang
# Runba P24 Windows 发行产物验收。
# 只读最终产物与 target/release 三件，不编译 Cargo/npm；以隔离临时目录、Inno 测试模式、
# 私有后台桌面与 Job 对象真实验证 ZIP、便携零插件首次启动、安装/覆盖升级/卸载保留/
# 自愿清数据、锁与路径越界/异常恢复；不写注册表、不建快捷方式、不碰真实剪贴板或正式数据。

[CmdletBinding()]
param(
    [string]$ArtifactsDir = '',
    [string]$BinDir = '',
    [string]$Version = '0.1.0',
    [ValidateSet('x64', 'arm64')][string]$Arch = 'x64',
    [string]$Report = '',
    [switch]$KeepTemp,
    [switch]$AllowPendingPortableRuntime
)

#requires -Version 7.0
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# 内嵌 Win32 与 PE 检查类：只做私有桌面、自有进程 Job、自有进程句柄与只读 PE 导入表解析。
# 不调用 SwitchDesktop/SetThreadDesktop、不注入输入、不枚举系统进程表、不访问剪贴板。
$script:NativeSource = @'
// @author kongweiguang
using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

namespace RunbaP24
{
    /// <summary>集中声明本次验收使用的 Win32 P/Invoke 与常量，限制系统调用范围。</summary>
    internal static class NativeMethods
    {
        internal const uint GENERIC_READ = 0x80000000;
        internal const uint GENERIC_WRITE = 0x40000000;
        internal const uint FILE_SHARE_READ = 0x1;
        internal const uint FILE_SHARE_WRITE = 0x2;
        internal const uint CREATE_ALWAYS = 2;
        internal const uint OPEN_EXISTING = 3;
        internal const uint FILE_ATTRIBUTE_NORMAL = 0x80;
        internal const uint STARTF_USESTDHANDLES = 0x100;
        internal const uint CREATE_SUSPENDED = 0x4;
        internal const uint CREATE_NO_WINDOW = 0x08000000;
        internal const uint JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x2000;
        internal const int JobObjectBasicProcessIdList = 3;
        internal const int JobObjectExtendedLimitInformation = 9;
        internal const uint WAIT_OBJECT_0 = 0;
        internal const uint WAIT_TIMEOUT = 0x102;
        internal const int UOI_NAME = 2;
        internal static readonly IntPtr InvalidHandleValue = new IntPtr(-1);

        [StructLayout(LayoutKind.Sequential)]
        internal struct SECURITY_ATTRIBUTES
        {
            public int nLength;
            public IntPtr lpSecurityDescriptor;
            public int bInheritHandle;
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        internal struct STARTUPINFOW
        {
            public uint cb;
            public IntPtr lpReserved;
            public IntPtr lpDesktop;
            public IntPtr lpTitle;
            public uint dwX;
            public uint dwY;
            public uint dwXSize;
            public uint dwYSize;
            public uint dwXCountChars;
            public uint dwYCountChars;
            public uint dwFillAttribute;
            public uint dwFlags;
            public ushort wShowWindow;
            public ushort cbReserved2;
            public IntPtr lpReserved2;
            public IntPtr hStdInput;
            public IntPtr hStdOutput;
            public IntPtr hStdError;
        }

        [StructLayout(LayoutKind.Sequential)]
        internal struct PROCESS_INFORMATION
        {
            public IntPtr hProcess;
            public IntPtr hThread;
            public uint dwProcessId;
            public uint dwThreadId;
        }

        [StructLayout(LayoutKind.Sequential)]
        internal struct JOBOBJECT_BASIC_LIMIT_INFORMATION
        {
            public long PerProcessUserTimeLimit;
            public long PerJobUserTimeLimit;
            public uint LimitFlags;
            public UIntPtr MinimumWorkingSetSize;
            public UIntPtr MaximumWorkingSetSize;
            public uint ActiveProcessLimit;
            public UIntPtr Affinity;
            public uint PriorityClass;
            public uint SchedulingClass;
        }

        [StructLayout(LayoutKind.Sequential)]
        internal struct IO_COUNTERS
        {
            public ulong ReadOperationCount;
            public ulong WriteOperationCount;
            public ulong OtherOperationCount;
            public ulong ReadTransferCount;
            public ulong WriteTransferCount;
            public ulong OtherTransferCount;
        }

        [StructLayout(LayoutKind.Sequential)]
        internal struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION
        {
            public JOBOBJECT_BASIC_LIMIT_INFORMATION BasicLimitInformation;
            public IO_COUNTERS IoInfo;
            public UIntPtr ProcessMemoryLimit;
            public UIntPtr JobMemoryLimit;
            public UIntPtr PeakProcessMemoryUsed;
            public UIntPtr PeakJobMemoryUsed;
        }

        [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        internal static extern IntPtr CreateDesktopW(
            string lpszDesktop, IntPtr lpszDevice, IntPtr pDevmode,
            uint dwFlags, uint dwDesiredAccess, IntPtr lpsa);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool CloseDesktop(IntPtr hDesktop);

        [DllImport("user32.dll")]
        internal static extern IntPtr GetThreadDesktop(uint dwThreadId);

        [DllImport("user32.dll")]
        internal static extern IntPtr GetProcessWindowStation();

        [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool GetUserObjectInformationW(
            IntPtr hObj, int nIndex, IntPtr pvInfo, uint nLength, out uint lpnLengthNeeded);

        [DllImport("kernel32.dll")]
        internal static extern uint GetCurrentThreadId();

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool CloseHandle(IntPtr hObject);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool AssignProcessToJobObject(IntPtr hJob, IntPtr hProcess);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        internal static extern IntPtr CreateJobObjectW(IntPtr lpJobAttributes, string lpName);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool SetInformationJobObject(
            IntPtr hJob, int infoClass, ref JOBOBJECT_EXTENDED_LIMIT_INFORMATION info, uint length);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool QueryInformationJobObject(
            IntPtr hJob, int infoClass, IntPtr info, uint length, out uint returnLength);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool TerminateJobObject(IntPtr hJob, uint uExitCode);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool CreateProcessW(
            string lpApplicationName, StringBuilder lpCommandLine,
            IntPtr lpProcessAttributes, IntPtr lpThreadAttributes,
            [MarshalAs(UnmanagedType.Bool)] bool bInheritHandles,
            uint dwCreationFlags, IntPtr lpEnvironment, string lpCurrentDirectory,
            ref STARTUPINFOW lpStartupInfo, out PROCESS_INFORMATION lpProcessInformation);

        [DllImport("kernel32.dll", SetLastError = true)]
        internal static extern uint ResumeThread(IntPtr hThread);

        [DllImport("kernel32.dll", SetLastError = true)]
        internal static extern uint WaitForSingleObject(IntPtr hHandle, uint dwMilliseconds);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool GetExitCodeProcess(IntPtr hProcess, out uint lpExitCode);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool TerminateProcess(IntPtr hProcess, uint uExitCode);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        internal static extern IntPtr CreateFileW(
            string lpFileName, uint dwDesiredAccess, uint dwShareMode,
            ref SECURITY_ATTRIBUTES lpSecurityAttributes, uint dwCreationDisposition,
            uint dwFlagsAndAttributes, IntPtr hTemplateFile);
    }

    /// <summary>自有进程有界等待结果，区分超时与真实退出码。</summary>
    public sealed class ExitResult
    {
        public bool Exited;
        public uint ExitCode;
    }

    /// <summary>自有句柄关闭结果，逐项记录便于报告清理失败。</summary>
    public sealed class CloseResult
    {
        public bool ProcessHandleClosed;
        public bool JobHandleClosed;
        public bool AllClosed;
    }

    /// <summary>私有后台桌面包装；只保存本次创建的桌面句柄，不切换当前桌面。</summary>
    public sealed class PrivateDesktop
    {
        private IntPtr _handle;
        private string _name;
        private bool _closed;

        internal PrivateDesktop(IntPtr handle, string name)
        {
            _handle = handle;
            _name = name;
        }

        public IntPtr Handle { get { return _handle; } }
        public string Name { get { return _name; } }

        /// <summary>关闭私有桌面句柄；幂等并返回 Win32 结果。</summary>
        public bool Close()
        {
            if (_closed) return true;
            _closed = true;
            if (_handle == IntPtr.Zero) return true;
            bool ok = NativeMethods.CloseDesktop(_handle);
            _handle = IntPtr.Zero;
            return ok;
        }
    }

    /// <summary>本次验收启动的进程包装：独立 Job、自有进程句柄与可查询 PID 列表。</summary>
    public sealed class HostProcess
    {
        private IntPtr _job;
        private IntPtr _process;
        private uint _pid;
        private string _desktopName;
        private bool _closed;

        internal HostProcess(IntPtr job, IntPtr process, uint pid, string desktopName)
        {
            _job = job;
            _process = process;
            _pid = pid;
            _desktopName = desktopName;
        }

        public uint HostPid { get { return _pid; } }
        public string DesktopName { get { return _desktopName; } }

        /// <summary>仅通过自有句柄判断进程存活，不查询系统其他进程。</summary>
        public bool HostAlive()
        {
            if (_closed || _process == IntPtr.Zero) return false;
            return NativeMethods.WaitForSingleObject(_process, 0) == NativeMethods.WAIT_TIMEOUT;
        }

        /// <summary>有界等待自有进程退出；超时返回 Exited=false 由脚本决定兜底。</summary>
        public ExitResult WaitForExit(int timeoutMs)
        {
            ExitResult result = new ExitResult();
            if (_closed || _process == IntPtr.Zero)
            {
                result.Exited = true;
                return result;
            }
            uint wait = NativeMethods.WaitForSingleObject(_process, (uint)Math.Max(0, timeoutMs));
            if (wait == NativeMethods.WAIT_OBJECT_0)
            {
                uint code = 0;
                NativeMethods.GetExitCodeProcess(_process, out code);
                result.Exited = true;
                result.ExitCode = code;
            }
            return result;
        }

        /// <summary>只枚举本 Job 的活动 PID，用于确认退出后没有本次启动的子进程残留。</summary>
        public uint[] QueryJobPids()
        {
            if (_job == IntPtr.Zero) return new uint[0];
            int capacity = 32;
            for (int attempt = 0; attempt < 10; attempt++)
            {
                int size = 8 + capacity * IntPtr.Size;
                IntPtr buffer = Marshal.AllocHGlobal(size);
                try
                {
                    uint returned = 0;
                    bool ok = NativeMethods.QueryInformationJobObject(
                        _job, NativeMethods.JobObjectBasicProcessIdList, buffer, (uint)size, out returned);
                    if (!ok)
                    {
                        int error = Marshal.GetLastWin32Error();
                        if (error == 234 || error == 122)
                        {
                            capacity *= 2;
                            continue;
                        }
                        throw new Exception("QueryInformationJobObject 失败（Win32 " + error + "）");
                    }
                    uint count = (uint)Marshal.ReadInt32(buffer, 4);
                    if (count > (uint)capacity)
                    {
                        capacity = (int)count + 8;
                        continue;
                    }
                    uint[] pids = new uint[count];
                    for (int i = 0; i < count; i++)
                    {
                        IntPtr value = Marshal.ReadIntPtr(buffer, 8 + i * IntPtr.Size);
                        pids[i] = unchecked((uint)value.ToInt64());
                    }
                    return pids;
                }
                finally
                {
                    Marshal.FreeHGlobal(buffer);
                }
            }
            throw new Exception("Job 活动进程列表超过查询上限");
        }

        /// <summary>仅终止本 Job 进程树的兜底路径。</summary>
        public bool TerminateJob()
        {
            if (_closed || _job == IntPtr.Zero) return true;
            return NativeMethods.TerminateJobObject(_job, 137);
        }

        /// <summary>关闭自有进程与 Job 句柄；Job 的 KILL_ON_JOB_CLOSE 只影响本次进程树。</summary>
        public CloseResult CloseResources()
        {
            CloseResult result = new CloseResult();
            if (_closed)
            {
                result.ProcessHandleClosed = true;
                result.JobHandleClosed = true;
                result.AllClosed = true;
                return result;
            }
            _closed = true;
            result.ProcessHandleClosed = _process == IntPtr.Zero || NativeMethods.CloseHandle(_process);
            _process = IntPtr.Zero;
            result.JobHandleClosed = _job == IntPtr.Zero || NativeMethods.CloseHandle(_job);
            _job = IntPtr.Zero;
            result.AllClosed = result.ProcessHandleClosed && result.JobHandleClosed;
            return result;
        }
    }

    /// <summary>无状态 Win32 入口：读取当前桌面、创建私有桌面并按私有桌面启动自有进程。</summary>
    public static class Native
    {
        /// <summary>读取当前线程桌面名称，仅用于前后对比证明未切换用户桌面。</summary>
        public static string GetCurrentDesktopName()
        {
            IntPtr desktop = NativeMethods.GetThreadDesktop(NativeMethods.GetCurrentThreadId());
            return GetUserObjectName(desktop, "当前线程桌面");
        }

        /// <summary>读取当前窗口站名称，作为环境证据记录。</summary>
        public static string GetCurrentWindowStationName()
        {
            IntPtr station = NativeMethods.GetProcessWindowStation();
            return GetUserObjectName(station, "当前窗口站");
        }

        /// <summary>读取 USEROBJECT 名称；失败抛出带 Win32 错误的异常。</summary>
        private static string GetUserObjectName(IntPtr handle, string label)
        {
            if (handle == IntPtr.Zero) throw new Exception("无法获取" + label + "句柄");
            uint needed = 0;
            NativeMethods.GetUserObjectInformationW(handle, NativeMethods.UOI_NAME, IntPtr.Zero, 0, out needed);
            if (needed == 0)
            {
                int error = Marshal.GetLastWin32Error();
                throw new Exception("查询" + label + "名称长度失败（Win32 " + error + "）");
            }
            IntPtr buffer = Marshal.AllocHGlobal((int)needed);
            try
            {
                uint written = 0;
                if (!NativeMethods.GetUserObjectInformationW(handle, NativeMethods.UOI_NAME, buffer, needed, out written))
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("读取" + label + "名称失败（Win32 " + error + "）");
                }
                return Marshal.PtrToStringUni(buffer) ?? "";
            }
            finally
            {
                Marshal.FreeHGlobal(buffer);
            }
        }

        /// <summary>创建唯一私有桌面并核对名称；不调用 SwitchDesktop。</summary>
        public static PrivateDesktop CreatePrivateDesktop(string desktopName)
        {
            IntPtr desktop = NativeMethods.CreateDesktopW(
                desktopName, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero);
            if (desktop == IntPtr.Zero)
            {
                int error = Marshal.GetLastWin32Error();
                throw new Exception("CreateDesktopW 失败（Win32 " + error + "）");
            }
            string actualName = GetUserObjectName(desktop, "私有桌面");
            if (actualName != desktopName)
            {
                NativeMethods.CloseDesktop(desktop);
                throw new Exception("私有桌面名称不一致：期望 " + desktopName + "，实际 " + actualName);
            }
            return new PrivateDesktop(desktop, desktopName);
        }

        /// <summary>按 Windows 命令行规则引用参数，避免路径空格或中文被错误拆参。</summary>
        private static string QuoteArgument(string arg)
        {
            if (string.IsNullOrEmpty(arg)) return "\"\"";
            bool needsQuotes = false;
            foreach (char ch in arg)
            {
                if (char.IsWhiteSpace(ch) || ch == '"')
                {
                    needsQuotes = true;
                    break;
                }
            }
            if (!needsQuotes) return arg;
            StringBuilder builder = new StringBuilder();
            builder.Append('"');
            int backslashes = 0;
            foreach (char ch in arg)
            {
                if (ch == '\\')
                {
                    backslashes++;
                }
                else if (ch == '"')
                {
                    builder.Append('\\', backslashes * 2 + 1);
                    builder.Append('"');
                    backslashes = 0;
                }
                else
                {
                    if (backslashes > 0)
                    {
                        builder.Append('\\', backslashes);
                        backslashes = 0;
                    }
                    builder.Append(ch);
                }
            }
            if (backslashes > 0) builder.Append('\\', backslashes * 2);
            builder.Append('"');
            return builder.ToString();
        }

        /// <summary>
        /// 在指定私有桌面以挂起方式启动进程并加入独立 Job，再恢复执行；输出写入独立日志文件。
        /// 这样宿主和它的子进程从创建起点就受 Job 约束，退出后可核对无残留。
        /// </summary>
        public static HostProcess LaunchOnDesktop(
            string desktopName, string exePath, string[] arguments, string workingDirectory,
            string stdoutPath, string stderrPath)
        {
            IntPtr job = IntPtr.Zero;
            IntPtr process = IntPtr.Zero;
            IntPtr thread = IntPtr.Zero;
            IntPtr stdinHandle = IntPtr.Zero;
            IntPtr stdoutHandle = IntPtr.Zero;
            IntPtr stderrHandle = IntPtr.Zero;
            IntPtr desktopNamePtr = IntPtr.Zero;
            try
            {
                job = NativeMethods.CreateJobObjectW(IntPtr.Zero, null);
                if (job == IntPtr.Zero)
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("CreateJobObjectW 失败（Win32 " + error + "）");
                }
                NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION limit =
                    new NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION();
                limit.BasicLimitInformation.LimitFlags = NativeMethods.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if (!NativeMethods.SetInformationJobObject(
                    job, NativeMethods.JobObjectExtendedLimitInformation, ref limit,
                    (uint)Marshal.SizeOf(typeof(NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION))))
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("SetInformationJobObject 失败（Win32 " + error + "）");
                }

                NativeMethods.SECURITY_ATTRIBUTES sa = new NativeMethods.SECURITY_ATTRIBUTES();
                sa.nLength = Marshal.SizeOf(typeof(NativeMethods.SECURITY_ATTRIBUTES));
                sa.lpSecurityDescriptor = IntPtr.Zero;
                sa.bInheritHandle = 1;
                uint share = NativeMethods.FILE_SHARE_READ | NativeMethods.FILE_SHARE_WRITE;
                stdinHandle = NativeMethods.CreateFileW(
                    "NUL", NativeMethods.GENERIC_READ, share, ref sa,
                    NativeMethods.OPEN_EXISTING, NativeMethods.FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
                stdoutHandle = NativeMethods.CreateFileW(
                    stdoutPath, NativeMethods.GENERIC_WRITE, share, ref sa,
                    NativeMethods.CREATE_ALWAYS, NativeMethods.FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
                stderrHandle = NativeMethods.CreateFileW(
                    stderrPath, NativeMethods.GENERIC_WRITE, share, ref sa,
                    NativeMethods.CREATE_ALWAYS, NativeMethods.FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
                if (stdinHandle == NativeMethods.InvalidHandleValue || stdoutHandle == NativeMethods.InvalidHandleValue ||
                    stderrHandle == NativeMethods.InvalidHandleValue)
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("创建重定向文件句柄失败（Win32 " + error + "）");
                }

                StringBuilder commandLine = new StringBuilder();
                commandLine.Append(QuoteArgument(exePath));
                foreach (string argument in arguments)
                {
                    commandLine.Append(' ');
                    commandLine.Append(QuoteArgument(argument));
                }
                desktopNamePtr = Marshal.StringToHGlobalUni(desktopName);
                NativeMethods.STARTUPINFOW startup = new NativeMethods.STARTUPINFOW();
                startup.cb = (uint)Marshal.SizeOf(typeof(NativeMethods.STARTUPINFOW));
                startup.lpDesktop = desktopNamePtr;
                startup.dwFlags = NativeMethods.STARTF_USESTDHANDLES;
                startup.hStdInput = stdinHandle;
                startup.hStdOutput = stdoutHandle;
                startup.hStdError = stderrHandle;
                NativeMethods.PROCESS_INFORMATION info;
                bool created = NativeMethods.CreateProcessW(
                    exePath, commandLine, IntPtr.Zero, IntPtr.Zero, true,
                    NativeMethods.CREATE_SUSPENDED | NativeMethods.CREATE_NO_WINDOW,
                    IntPtr.Zero, workingDirectory, ref startup, out info);
                if (!created)
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("CreateProcessW 失败（Win32 " + error + "）");
                }
                process = info.hProcess;
                thread = info.hThread;
                if (!NativeMethods.AssignProcessToJobObject(job, process))
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("AssignProcessToJobObject 失败（Win32 " + error + "）");
                }
                uint resumed = NativeMethods.ResumeThread(thread);
                if (resumed == 0xFFFFFFFF)
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("ResumeThread 失败（Win32 " + error + "）");
                }
                NativeMethods.CloseHandle(thread);
                thread = IntPtr.Zero;
                HostProcess host = new HostProcess(job, process, info.dwProcessId, desktopName);
                job = IntPtr.Zero;
                process = IntPtr.Zero;
                return host;
            }
            catch
            {
                if (process != IntPtr.Zero)
                {
                    NativeMethods.TerminateJobObject(job, 137);
                    NativeMethods.TerminateProcess(process, 137);
                    NativeMethods.WaitForSingleObject(process, 5000);
                    NativeMethods.CloseHandle(process);
                }
                if (thread != IntPtr.Zero) NativeMethods.CloseHandle(thread);
                if (job != IntPtr.Zero) NativeMethods.CloseHandle(job);
                throw;
            }
            finally
            {
                if (stdinHandle != NativeMethods.InvalidHandleValue && stdinHandle != IntPtr.Zero) NativeMethods.CloseHandle(stdinHandle);
                if (stdoutHandle != NativeMethods.InvalidHandleValue && stdoutHandle != IntPtr.Zero) NativeMethods.CloseHandle(stdoutHandle);
                if (stderrHandle != NativeMethods.InvalidHandleValue && stderrHandle != IntPtr.Zero) NativeMethods.CloseHandle(stderrHandle);
                if (desktopNamePtr != IntPtr.Zero) Marshal.FreeHGlobal(desktopNamePtr);
            }
        }
    }

    /// <summary>只读 PE 导入表解析器，用于核对三件运行时可执行文件仅依赖系统 DLL。</summary>
    public static class PeInspector
    {
        private struct Section
        {
            public uint VirtualAddress;
            public uint VirtualSize;
            public uint RawPointer;
            public uint RawSize;
        }

        /// <summary>读取 PE32+ 普通导入与延迟导入 DLL 名；所有越界都按格式错误拒绝，避免错误解析掩盖缺依赖。</summary>
        public static string[] GetImports(string path)
        {
            byte[] bytes = File.ReadAllBytes(path);
            if (bytes.Length < 0x40 || bytes[0] != (byte)'M' || bytes[1] != (byte)'Z')
                throw new InvalidDataException("缺少 MZ 头：" + path);
            int pe = BitConverter.ToInt32(bytes, 0x3C);
            if (pe < 0 || pe + 24 > bytes.Length || BitConverter.ToUInt32(bytes, pe) != 0x00004550u)
                throw new InvalidDataException("缺少 PE 签名：" + path);
            int coff = pe + 4;
            int sections = BitConverter.ToUInt16(bytes, coff + 2);
            int optionalSize = BitConverter.ToUInt16(bytes, coff + 16);
            int optional = coff + 20;
            if (BitConverter.ToUInt16(bytes, optional) != 0x20B)
                throw new InvalidDataException("不是 PE32+：" + path);
            int sectionTable = optional + optionalSize;
            List<Section> list = new List<Section>();
            for (int i = 0; i < sections; i++)
            {
                int offset = sectionTable + i * 40;
                if (offset + 40 > bytes.Length) throw new InvalidDataException("节表越界：" + path);
                Section s = new Section();
                s.VirtualSize = BitConverter.ToUInt32(bytes, offset + 8);
                s.VirtualAddress = BitConverter.ToUInt32(bytes, offset + 12);
                s.RawSize = BitConverter.ToUInt32(bytes, offset + 16);
                s.RawPointer = BitConverter.ToUInt32(bytes, offset + 20);
                list.Add(s);
            }
            int dataDir = optional + 112;
            if (dataDir + 16 > optional + optionalSize) throw new InvalidDataException("数据目录越界：" + path);
            uint importRva = BitConverter.ToUInt32(bytes, dataDir + 8);
            uint delayRva = 0;
            if (dataDir + 14 * 8 <= optional + optionalSize)
                delayRva = BitConverter.ToUInt32(bytes, dataDir + 13 * 8);
            HashSet<string> names = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            if (importRva != 0)
            {
                int desc = RvaToOffset(list, importRva, bytes.Length, path);
                while (desc + 20 <= bytes.Length)
                {
                    uint nameRva = BitConverter.ToUInt32(bytes, desc + 12);
                    uint firstThunk = BitConverter.ToUInt32(bytes, desc + 16);
                    if (nameRva == 0 && firstThunk == 0)
                    {
                        uint originalThunk = BitConverter.ToUInt32(bytes, desc + 0);
                        if (originalThunk == 0) break;
                    }
                    if (nameRva != 0)
                    {
                        string name = ReadCString(bytes, RvaToOffset(list, nameRva, bytes.Length, path));
                        if (name.Length > 0) names.Add(name);
                    }
                    desc += 20;
                }
            }
            if (delayRva != 0)
            {
                int desc = RvaToOffset(list, delayRva, bytes.Length, path);
                for (int i = 0; i < 256 && desc + 32 <= bytes.Length; i++)
                {
                    uint attrs = BitConverter.ToUInt32(bytes, desc);
                    uint nameRva = BitConverter.ToUInt32(bytes, desc + 4);
                    uint module = BitConverter.ToUInt32(bytes, desc + 12);
                    if (attrs == 0 && nameRva == 0 && module == 0) break;
                    if (nameRva != 0)
                    {
                        try
                        {
                            string name = ReadCString(bytes, RvaToOffset(list, nameRva, bytes.Length, path));
                            if (name.Length > 0) names.Add(name);
                        }
                        catch (Exception)
                        {
                            // 延迟导入表字段可能为 VA；只读解析失败时忽略该条，不掩盖普通导入依赖。
                        }
                    }
                    desc += 32;
                }
            }
            List<string> result = new List<string>(names);
            result.Sort(StringComparer.OrdinalIgnoreCase);
            return result.ToArray();
        }

        /// <summary>把 RVA 映射到文件偏移并校验落在节原始数据范围内，防止畸形目录造成越界读取。</summary>
        private static int RvaToOffset(List<Section> sections, uint rva, int fileLength, string path)
        {
            foreach (Section s in sections)
            {
                uint span = Math.Max(s.VirtualSize, s.RawSize);
                if (rva >= s.VirtualAddress && rva < s.VirtualAddress + span)
                {
                    uint delta = rva - s.VirtualAddress;
                    if (delta >= s.RawSize) throw new InvalidDataException("RVA 不在原始数据内：" + path);
                    long offset = (long)s.RawPointer + delta;
                    if (offset < 0 || offset >= fileLength) throw new InvalidDataException("RVA 映射越界：" + path);
                    return (int)offset;
                }
            }
            throw new InvalidDataException("无法映射 RVA：" + path);
        }

        /// <summary>读取以 NUL 结尾的 ASCII 导入名，限制长度避免畸形数据无限扫描。</summary>
        private static string ReadCString(byte[] bytes, int offset)
        {
            int end = offset;
            while (end < bytes.Length && end - offset < 512 && bytes[end] != 0) end++;
            if (end >= bytes.Length || bytes[end] != 0) throw new InvalidDataException("导入名未终止");
            return Encoding.ASCII.GetString(bytes, offset, end - offset);
        }
    }
}
'@

# 解析主仓根、默认产物与报告路径；相对路径按主仓根展开，仍要求产物目录绝对路径语义。
function Resolve-Paths {
    $repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
    if (-not (Test-Path -LiteralPath (Join-Path $repo 'Cargo.toml') -PathType Leaf)) {
        throw "无法定位主仓根目录：$repo"
    }
    $artifacts = if ($ArtifactsDir -ne '') { [System.IO.Path]::GetFullPath($ArtifactsDir) } else { Join-Path $repo 'dist\windows-x64' }
    $bin = if ($BinDir -ne '') { [System.IO.Path]::GetFullPath($BinDir) } else { Join-Path $repo 'target\release' }
    $reportPath = if ($Report -ne '') { [System.IO.Path]::GetFullPath($Report) } else { Join-Path $artifacts 'verification.json' }
    return [pscustomobject]@{ repo = $repo; artifacts = $artifacts; bin = $bin; report = $reportPath }
}

# 计算文件小写 SHA-256，与打包清单、SHA256SUMS 统一格式。
function Get-Sha256Hex([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 写 UTF-8 无 BOM 文本，避免报告与清单被编码前缀污染。
function Write-Utf8Text([string]$Path, [string]$Text) {
    [System.IO.File]::WriteAllText($Path, $Text, [System.Text.UTF8Encoding]::new($false))
}

# 以固定深度写 JSON 报告（UTF-8 无 BOM），供人工阅读与后续机器核对。
function Write-JsonFile([string]$Path, [object]$Value) {
    $parent = Split-Path -Parent $Path
    if ($parent -and (-not (Test-Path -LiteralPath $parent -PathType Container))) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    Write-Utf8Text -Path $Path -Text (($Value | ConvertTo-Json -Depth 24) + "`n")
}

# 控制台日志统一走 stdout，失败明细写入最终报告供复核。
function Write-Step([string]$Message) {
    Write-Host "[verify] $Message"
}

# 记录一项验收结果；每项包含稳定 id、通过标记、摘要与可选证据。
function Add-Check([string]$Id, [bool]$Pass, [string]$Detail, [object]$Evidence = $null) {
    $record = [ordered]@{ id = $Id; pass = $Pass; detail = $Detail }
    if ($null -ne $Evidence) { $record['evidence'] = $Evidence }
    $script:Checks.Add($record)
    $tag = if ($Pass) { 'PASS' } else { 'FAIL' }
    Write-Host "[$tag] $Id - $Detail"
}

# 读取文本尾部，兼容宿主/安装日志仍被写入的情况，只用于失败诊断。
function Read-LogTail([string]$Path, [int]$MaxChars = 3000) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return '' }
    try {
        $text = [System.IO.File]::ReadAllText($Path)
        if ($text.Length -gt $MaxChars) { return $text.Substring($text.Length - $MaxChars) }
        return $text
    }
    catch {
        return "<无法读取日志：$($_.Exception.Message)>"
    }
}

# 读取 Inno Setup/卸载日志（UTF-16LE），用于确认测试模式操作与升级/卸载路径。
function Read-InnoLog([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return '' }
    try {
        return [System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::Unicode)
    }
    catch {
        return ''
    }
}

# 启动外部进程并捕获输出/错误与退出码；支持子进程环境覆盖，避免修改当前用户全局环境。
function Invoke-ProcessCapture {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [string[]]$Arguments = @(),
        [int]$TimeoutMs = 60000,
        [hashtable]$EnvOverrides = @{},
        [string]$WorkingDirectory = ''
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $FilePath
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    if ($WorkingDirectory -ne '') { $psi.WorkingDirectory = $WorkingDirectory }
    foreach ($argument in $Arguments) { $psi.ArgumentList.Add($argument) }
    foreach ($key in $EnvOverrides.Keys) {
        $psi.Environment[$key] = [string]$EnvOverrides[$key]
    }
    $process = [System.Diagnostics.Process]::Start($psi)
    if ($null -eq $process) { throw "无法启动进程：$FilePath" }
    try {
        $outTask = $process.StandardOutput.ReadToEndAsync()
        $errTask = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit($TimeoutMs)) {
            try { $process.Kill($true) } catch { }
            throw "进程超时（${TimeoutMs}ms）：$FilePath"
        }
        $process.WaitForExit()
        return [pscustomobject]@{
            exitCode = $process.ExitCode
            stdout = $outTask.GetAwaiter().GetResult()
            stderr = $errTask.GetAwaiter().GetResult()
        }
    }
    finally {
        $process.Dispose()
    }
}

# 在同一进程环境中短暂覆盖变量后启动私有桌面进程；子进程继承后立即恢复，绝不写入用户/系统环境。
function Launch-OnDesktopWithEnv {
    param(
        [string]$Desktop,
        [string]$ExePath,
        [string[]]$Arguments,
        [string]$WorkingDirectory,
        [string]$StdoutPath,
        [string]$StderrPath,
        [hashtable]$EnvOverrides = @{}
    )
    $saved = @{}
    try {
        foreach ($key in $EnvOverrides.Keys) {
            $saved[$key] = [System.Environment]::GetEnvironmentVariable($key, 'Process')
            [System.Environment]::SetEnvironmentVariable($key, [string]$EnvOverrides[$key], 'Process')
        }
        return [RunbaP24.Native]::LaunchOnDesktop($Desktop, $ExePath, $Arguments, $WorkingDirectory, $StdoutPath, $StderrPath)
    }
    finally {
        foreach ($key in $saved.Keys) {
            [System.Environment]::SetEnvironmentVariable($key, $saved[$key], 'Process')
        }
    }
}

# 轮询 status 直到实例就绪；只做只读 IPC 查询，不依赖窗口/前台输入。
function Wait-RunbaStatus {
    param([string]$RunbaExe, [string]$Profile, [int]$TimeoutSeconds = 25)
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    $lastError = ''
    while ([DateTime]::UtcNow -lt $deadline) {
        $result = Invoke-ProcessCapture -FilePath $RunbaExe -Arguments @('status', '--profile', $Profile) -TimeoutMs 5000
        if ($result.exitCode -eq 0 -and $result.stdout.Trim() -ne '') {
            try {
                $json = $result.stdout | ConvertFrom-Json
                if ($null -ne $json.pid -or $null -ne $json.profile) {
                    return [pscustomobject]@{ ok = $true; status = $json; raw = $result.stdout; lastError = '' }
                }
            }
            catch {
                $lastError = "status JSON 解析失败：$($_.Exception.Message)"
            }
        }
        else {
            $lastError = ($result.stderr + ' ' + $result.stdout).Trim()
        }
        Start-Sleep -Milliseconds 300
    }
    return [pscustomobject]@{ ok = $false; status = $null; raw = ''; lastError = $lastError }
}

# 通过真实 CLI 请求退出并等待本次 Job 清空；超时才兜底终止本次自有 Job。
function Stop-RunbaHost {
    param([object]$HostHandle, [string]$RunbaExe, [string]$Profile)
    $quit = Invoke-ProcessCapture -FilePath $RunbaExe -Arguments @('quit', '--profile', $Profile) -TimeoutMs 15000
    $exited = $false
    for ($i = 0; $i -lt 40; $i++) {
        if (-not $HostHandle.HostAlive()) {
            $exited = $true
            break
        }
        Start-Sleep -Milliseconds 250
    }
    if (-not $exited) {
        $HostHandle.TerminateJob()
        $HostHandle.WaitForExit(5000) | Out-Null
    }
    $pids = @($HostHandle.QueryJobPids())
    for ($j = 0; $j -lt 30 -and $pids.Count -gt 0; $j++) {
        Start-Sleep -Milliseconds 150
        $pids = @($HostHandle.QueryJobPids())
    }
    $closed = $HostHandle.CloseResources()
    return [pscustomobject]@{
        quitExitCode = $quit.exitCode
        quitStdout = $quit.stdout.Trim()
        quitStderr = $quit.stderr.Trim()
        processExited = $exited
        residualJobPids = $pids
        handlesClosed = $closed.AllClosed
    }
}

# 对目录内所有文件按相对路径/大小/哈希生成快照，用于证明卸载/升级保留数据且未改动内容。
function Get-TreeSnapshot {
    param([string]$Directory)
    $files = [System.Collections.Generic.List[object]]::new()
    if (Test-Path -LiteralPath $Directory -PathType Container) {
        $root = (Resolve-Path -LiteralPath $Directory).Path
        foreach ($item in Get-ChildItem -LiteralPath $root -Recurse -Force -File | Sort-Object FullName) {
            $relative = $item.FullName.Substring($root.Length).TrimStart('\').Replace('\', '/')
            $files.Add([ordered]@{ path = $relative; size = [int64]$item.Length; sha256 = Get-Sha256Hex $item.FullName })
        }
    }
    $text = ($files | ConvertTo-Json -Compress -Depth 8)
    return [pscustomobject]@{ exists = (Test-Path -LiteralPath $Directory -PathType Container); count = $files.Count; files = $files; digestText = $text }
}

# 校验目录内只含允许的插件空状态：plugins 目录无子目录/无 .runba 包/registry.json 不存在或插件数组为空。
function Test-ZeroPluginsData {
    param([string]$DataDir)
    $pluginsDir = Join-Path $DataDir 'plugins'
    $details = [ordered]@{
        pluginsDir = $pluginsDir
        pluginsDirExists = Test-Path -LiteralPath $pluginsDir -PathType Container
        subdirs = @()
        registryExists = $false
        registryPluginCount = 0
        runbaPackages = @()
    }
    if ($details.pluginsDirExists) {
        $details.subdirs = @(Get-ChildItem -LiteralPath $pluginsDir -Force -Directory | Select-Object -ExpandProperty Name)
        $registryPath = Join-Path $pluginsDir 'registry.json'
        if (Test-Path -LiteralPath $registryPath -PathType Leaf) {
            $details.registryExists = $true
            try {
                $registry = Get-Content -LiteralPath $registryPath -Raw -Encoding UTF8 | ConvertFrom-Json
                if ($null -ne $registry.plugins) {
                    $details.registryPluginCount = @($registry.plugins).Count
                }
            }
            catch {
                $details.registryPluginCount = -1
            }
        }
    }
    if (Test-Path -LiteralPath $DataDir -PathType Container) {
        $details.runbaPackages = @(Get-ChildItem -LiteralPath $DataDir -Recurse -Force -File -Filter '*.runba' | Select-Object -ExpandProperty FullName)
    }
    # 全新零插件状态下 plugins 目录可能尚未由后台初始化创建；目录缺失也代表没有插件，只需确认无子目录/注册表/包。
    $ok = ($details.subdirs.Count -eq 0) -and ($details.registryPluginCount -eq 0) -and ($details.runbaPackages.Count -eq 0)
    return [pscustomobject]@{ ok = $ok; details = $details }
}

# 安全解压 ZIP：先验证全部条目不得为绝对路径/父目录/盘符/反斜杠逃逸，再解压；失败时清理目标目录。
function Expand-RunbaZipSafe {
    param([Parameter(Mandatory = $true)][string]$ZipPath, [Parameter(Mandatory = $true)][string]$Destination)
    Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop
    Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop
    $destFull = [System.IO.Path]::GetFullPath($Destination).TrimEnd('\')
    $destPrefix = $destFull + '\'
    $entries = @()
    $archive = $null
    try {
        $archive = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
        foreach ($entry in $archive.Entries) {
            $name = $entry.FullName
            if ([string]::IsNullOrWhiteSpace($name)) { throw 'ZIP 条目名为空' }
            if ($name.StartsWith('/') -or $name.StartsWith('\') -or $name.Contains('\') -or
                $name.Contains(':') -or ($name -match '(^|/)\.\.($|/)')) {
                throw "拒绝不安全 ZIP 条目：$name"
            }
            $target = [System.IO.Path]::GetFullPath((Join-Path $destFull $name.Replace('/', '\')))
            if ((-not $target.StartsWith($destPrefix, [System.StringComparison]::OrdinalIgnoreCase)) -or
                $target.Equals($destFull, [System.StringComparison]::OrdinalIgnoreCase)) {
                throw "ZIP 条目越出目标目录：$name"
            }
            $entries += [pscustomobject]@{ entry = $entry; target = $target; isDir = $name.EndsWith('/') }
        }
        if (Test-Path -LiteralPath $destFull) {
            Remove-Item -LiteralPath $destFull -Recurse -Force
        }
        New-Item -ItemType Directory -Path $destFull | Out-Null
        foreach ($item in $entries) {
            if ($item.isDir) {
                New-Item -ItemType Directory -Path $item.target -Force | Out-Null
            }
            else {
                $parent = Split-Path -Parent $item.target
                if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
                    New-Item -ItemType Directory -Path $parent -Force | Out-Null
                }
                $input = $item.entry.Open()
                $output = [System.IO.File]::Open($item.target, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write, [System.IO.FileShare]::None)
                try { $input.CopyTo($output) }
                finally { $input.Dispose(); $output.Dispose() }
            }
        }
    }
    catch {
        if (Test-Path -LiteralPath $destFull) {
            Remove-Item -LiteralPath $destFull -Recurse -Force -ErrorAction SilentlyContinue
        }
        throw
    }
    finally {
        if ($null -ne $archive) { $archive.Dispose() }
    }
}

# 在临时目录创建用于拒绝测试的恶意/损坏 ZIP，验证安全解压不会越界且失败后无残留文件。
function New-ZipForNegativeTest {
    param([string]$ZipPath, [string]$Mode)
    Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop
    if ($Mode -eq 'traversal') {
        $stream = [System.IO.File]::Open($ZipPath, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
        try {
            $archive = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Create, $false)
            try {
                $entry = $archive.CreateEntry('../escape.txt')
                $writer = [System.IO.StreamWriter]::new($entry.Open())
                try { $writer.Write('escape') } finally { $writer.Dispose() }
            }
            finally { $archive.Dispose() }
        }
        finally { $stream.Dispose() }
    }
}

# 调用 ISCC 编译测试专用旧版本安装包（0.9.0），不调用 package.ps1/版本一致性校验，验证真实覆盖升级。
function Build-PreviousInstaller {
    param([string]$Iscc, [string]$IssPath, [string]$SourceDir, [string]$OutputDir, [string]$OutputBase)
    New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null
    $isccArgs = @(
        '/Q', '/DVersion=0.9.0', '/DVersionNumeric=0.9.0.0', '/DArch=x64',
        "/DSourceDir=$SourceDir", "/DOutputDir=$OutputDir", "/DOutputBaseFilename=$OutputBase", $IssPath
    )
    $result = Invoke-ProcessCapture -FilePath $Iscc -Arguments $isccArgs -TimeoutMs 600000
    if ($result.exitCode -ne 0) {
        throw "旧版本测试安装包编译失败（$($result.exitCode)）：$($result.stdout.Trim()) $($result.stderr.Trim())"
    }
    $setup = Join-Path $OutputDir "$OutputBase.exe"
    if (-not (Test-Path -LiteralPath $setup -PathType Leaf)) { throw "旧版本测试安装包未生成：$setup" }
    return $setup
}

# 解析主仓根中 Inno 编译器（与 package.ps1 相同查找顺序，但不修改脚本）。
function Find-Iscc {
    $candidates = @()
    if ($env:ISCC -and $env:ISCC.Trim() -ne '') { $candidates += $env:ISCC.Trim() }
    if ($env:LOCALAPPDATA) { $candidates += (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe') }
    if (${env:ProgramFiles(x86)}) { $candidates += (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe') }
    $cmd = Get-Command 'ISCC.exe' -ErrorAction SilentlyContinue
    if ($null -ne $cmd) { $candidates += $cmd.Source }
    foreach ($candidate in $candidates) {
        if (($candidate -ne '') -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }
    return ''
}

# 校验字符串是否为指定架构 PE machine；返回 PE 基本信息用于报告。
function Get-PeMachineValue([string]$Path) {
    $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        $reader = [System.IO.BinaryReader]::new($stream)
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw "缺少 MZ 头：$Path" }
        $stream.Position = 0x3C
        $pe = $reader.ReadInt32()
        $stream.Position = $pe
        if ($reader.ReadUInt32() -ne 0x00004550) { throw "缺少 PE 签名：$Path" }
        $machine = $reader.ReadUInt16()
        return [pscustomobject]@{ machine = [int]$machine; machineHex = ('0x{0:X4}' -f $machine) }
    }
    finally {
        $stream.Dispose()
    }
}

$script:Checks = [System.Collections.Generic.List[object]]::new()
$script:Pending = [System.Collections.Generic.List[object]]::new()
$script:AllowPendingPortableRuntime = [bool]$AllowPendingPortableRuntime
$script:RunRoot = $null
$script:Desktop = $null
$script:Hosts = [System.Collections.Generic.List[object]]::new()
$script:Paths = $null
$script:StartedUtc = [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
$script:CurrentDesktopBefore = ''
$script:CurrentDesktopAfter = ''
$script:WindowStation = ''
$script:Cleanup = [ordered]@{}
$script:SystemBefore = $null
$setupName = "Runba-$Version-windows-$Arch-setup.exe"
$zipName = "Runba-$Version-windows-$Arch-portable.zip"
$manifestName = "Runba-$Version-windows-$Arch-manifest.json"
$setupPath = ''
$zipPath = ''
$manifestPath = ''
$setupSha = ''
$zipSha = ''
$setupSig = ''
$signingPerformed = $false
$exitCode = 2

try {
    if (-not ('RunbaP24.Native' -as [type])) {
        Add-Type -TypeDefinition $script:NativeSource -Language CSharp -ErrorAction Stop
    }
} catch {
    Write-Host "初始化 Win32/PE 辅助类失败：$($_.Exception.Message)" -ForegroundColor Red
    exit 2
}

try {
    $script:Paths = Resolve-Paths
    $artifactDir = $script:Paths.artifacts
    $binDir = $script:Paths.bin
    $reportPath = $script:Paths.report
    $runId = 'runba-p24w-verify-' + [DateTime]::UtcNow.ToString('yyyyMMddHHmmss') + '-pid' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $script:RunRoot = Join-Path ([System.IO.Path]::GetTempPath()) $runId
    if ($script:RunRoot -match '\\target\\soak(\\|$)') { throw '验收临时目录不得位于 target/soak' }
    New-Item -ItemType Directory -Path $script:RunRoot, (Join-Path $script:RunRoot 'logs') -Force | Out-Null

    $script:CurrentDesktopBefore = [RunbaP24.Native]::GetCurrentDesktopName()
    $script:WindowStation = [RunbaP24.Native]::GetCurrentWindowStationName()
    $script:SystemBefore = [ordered]@{
        uninstallKeyExists = Test-Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1'
        softwareKeyExists = Test-Path 'HKCU:\Software\Runba'
    }

    $setupName = "Runba-$Version-windows-$Arch-setup.exe"
    $zipName = "Runba-$Version-windows-$Arch-portable.zip"
    $manifestName = "Runba-$Version-windows-$Arch-manifest.json"
    $setupPath = Join-Path $artifactDir $setupName
    $zipPath = Join-Path $artifactDir $zipName
    $manifestPath = Join-Path $artifactDir $manifestName
    $sumsPath = Join-Path $artifactDir 'SHA256SUMS.txt'

    $missing = @(@($setupPath, $zipPath, $manifestPath, $sumsPath) | Where-Object { -not (Test-Path -LiteralPath $_ -PathType Leaf) })
    Add-Check 'artifact_presence' ($missing.Count -eq 0) $(if ($missing.Count -eq 0) { "四个产物文件齐全：$artifactDir" } else { "缺少产物：$($missing -join ', ')" })
    if ($missing.Count -ne 0) { throw '产物缺失，后续验收终止' }

    $setupSha = Get-Sha256Hex $setupPath
    $zipSha = Get-Sha256Hex $zipPath
    $manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $sumMap = @{}
    foreach ($line in Get-Content -LiteralPath $sumsPath -Encoding UTF8) {
        $trim = $line.Trim()
        if ($trim -eq '') { continue }
        if ($trim -notmatch '^([0-9a-fA-F]{64})  (.+)$') { throw "SHA256SUMS 格式非法：$trim" }
        $sumMap[$Matches[2]] = $Matches[1].ToLowerInvariant()
    }
    $sumsOk = $sumMap.ContainsKey($setupName) -and $sumMap.ContainsKey($zipName) -and
        ($sumMap[$setupName] -eq $setupSha) -and ($sumMap[$zipName] -eq $zipSha)
    $manifestMatches = ($manifest.product -eq 'Runba') -and ($manifest.version -eq $Version) -and ($manifest.arch -eq $Arch) -and
        ($manifest.artifacts.setup.name -eq $setupName) -and ($manifest.artifacts.setup.sha256 -eq $setupSha) -and
        ($manifest.artifacts.portableZip.name -eq $zipName) -and ($manifest.artifacts.portableZip.sha256 -eq $zipSha)
    $setupSig = (Get-AuthenticodeSignature -LiteralPath $setupPath).Status.ToString()
    $signingPerformed = [bool]$manifest.signing.performed
    $manifestSigningHonest = ($null -ne $manifest.signing.note) -and ($manifest.signing.formalGate -eq 'packaging/windows/signing-gate.ps1') -and (
        (($manifest.signing.performed -eq $false) -and ($setupSig -eq 'NotSigned')) -or
        (($manifest.signing.performed -eq $true) -and ($manifest.signing.verified -eq $true) -and ($setupSig -eq 'Valid'))
    )
    Add-Check 'artifact_hashes_manifest_and_signing' ($sumsOk -and $manifestMatches -and $manifestSigningHonest) (
        "setup=$setupSha zip=$zipSha sums=$sumsOk manifest=$manifestMatches signing.performed=$($manifest.signing.performed) setupAuthenticode=$setupSig") ([ordered]@{
            setupSha256 = $setupSha
            zipSha256 = $zipSha
            setupSize = (Get-Item -LiteralPath $setupPath).Length
            zipSize = (Get-Item -LiteralPath $zipPath).Length
            manifestSha256 = Get-Sha256Hex $manifestPath
            setupAuthenticodeStatus = $setupSig
        })
    $signingGateOk = (($setupSig -eq 'NotSigned') -and ($manifest.signing.performed -eq $false)) -or
        (($setupSig -eq 'Valid') -and ($manifest.signing.performed -eq $true) -and ($manifest.signing.verified -eq $true))
    Add-Check 'signing_gate_not_faked' $signingGateOk (
        "签名状态如实：Authenticode=$setupSig，manifest.signing.performed=$($manifest.signing.performed)，verified=$($manifest.signing.verified)") ([ordered]@{
            setupAuthenticodeStatus = $setupSig
            rawSignatureSubject = (Get-AuthenticodeSignature -LiteralPath $setupPath).SignerCertificate
        })
    $manifestRaw = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8
    $manifestHasIscc = ($manifestRaw -match '"iscc"\s*:')
    $manifestHasLocalPath = ($manifestRaw -match '[A-Za-z]:\\Users\\' -or $manifestRaw -match 'AppData\\Local\\Programs\\Inno')
    Add-Check 'manifest_no_local_tool_path' ((-not $manifestHasIscc) -and (-not $manifestHasLocalPath)) (
        "manifest.iscc=$manifestHasIscc localUserPath=$manifestHasLocalPath installerTool=$($manifest.installerTool)")

    $expectedPayload = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe')
    $expectedMachine = if ($Arch -eq 'x64') { 0x8664 } else { 0xAA64 }
    $binChecksOk = $true
    $binDetails = @()
    foreach ($name in $expectedPayload) {
        $manifestBin = $manifest.binaries | Where-Object { $_.name -eq $name } | Select-Object -First 1
        $binPath = Join-Path $binDir $name
        if (($null -eq $manifestBin) -or (-not (Test-Path -LiteralPath $binPath -PathType Leaf))) {
            $binChecksOk = $false
            $binDetails += "$name missing"
            continue
        }
        $actualHash = Get-Sha256Hex $binPath
        $pe = Get-PeMachineValue $binPath
        $ok = ($actualHash -eq $manifestBin.sha256) -and ($pe.machine -eq $expectedMachine) -and ($manifestBin.peMachine -match '0x')
        if (-not $ok) { $binChecksOk = $false }
        $binDetails += [ordered]@{ name = $name; sha256 = $actualHash; matchesManifest = ($actualHash -eq $manifestBin.sha256); peMachine = $pe.machineHex }
    }
    Add-Check 'input_binaries_match_manifest_and_arch' $binChecksOk ("三件输入哈希/架构核对：$($binDetails | ConvertTo-Json -Compress -Depth 6)") $binDetails

    # 打包脚本异常恢复：用错误架构触发失败，既有 OutDir 必须原样保留且不留下半成品。
    try {
        $pkgFailOut = Join-Path $script:RunRoot 'pkg-fail-out'
        New-Item -ItemType Directory -Path $pkgFailOut -Force | Out-Null
        $sentinelPath = Join-Path $pkgFailOut 'keep.sentinel'
        Write-Utf8Text -Path $sentinelPath -Text "keep`n"
        $wrongArch = if ($Arch -eq 'x64') { 'arm64' } else { 'x64' }
        $pwshExe = Join-Path $PSHOME 'pwsh.exe'
        $pkgFail = Invoke-ProcessCapture -FilePath $pwshExe -Arguments @('-NoProfile', '-File', (Join-Path $PSScriptRoot 'package.ps1'), '-BinDir', $binDir, '-OutDir', $pkgFailOut, '-Version', $Version, '-Arch', $wrongArch) -TimeoutMs 30000
        $outNamesAfterFail = @(Get-ChildItem -LiteralPath $pkgFailOut -Force | Select-Object -ExpandProperty Name)
        $pkgFailSafe = ($pkgFail.exitCode -ne 0) -and (Test-Path -LiteralPath $sentinelPath -PathType Leaf) -and (@($outNamesAfterFail | Where-Object { $_ -ne 'keep.sentinel' }).Count -eq 0)
        Add-Check 'package_script_failure_leaves_outdir_untouched' $pkgFailSafe (
            "wrongArch=$wrongArch exit=$($pkgFail.exitCode) sentinelKept=$(Test-Path -LiteralPath $sentinelPath) outEntries=$($outNamesAfterFail -join ',')") ([ordered]@{ stderr = $pkgFail.stderr.Trim(); stdout = $pkgFail.stdout.Trim() })
    }
    catch {
        Add-Check 'package_script_failure_leaves_outdir_untouched' $false ("打包异常恢复核对失败：$($_.Exception.Message)")
    }

    # 正式签名门禁预检查：默认模式必须失败关闭，本地未签名校验必须如实通过；不执行任何签名或凭据访问。
    try {
        $gateScript = Join-Path $PSScriptRoot 'signing-gate.ps1'
        $pwshForGate = Join-Path $PSHOME 'pwsh.exe'
        $gateLocal = Invoke-ProcessCapture -FilePath $pwshForGate -Arguments @('-NoProfile', '-File', $gateScript, '-ArtifactsDir', $artifactDir, '-AllowUnsignedLocalTest') -TimeoutMs 30000
        $gateFormal = Invoke-ProcessCapture -FilePath $pwshForGate -Arguments @('-NoProfile', '-File', $gateScript, '-ArtifactsDir', $artifactDir) -TimeoutMs 30000
        $gateOk = ($gateLocal.exitCode -eq 0) -and ($gateFormal.exitCode -ne 0)
        Add-Check 'formal_signing_gate_fail_closed' $gateOk (
            "localUnsignedExit=$($gateLocal.exitCode) formalUnconfiguredExit=$($gateFormal.exitCode)（默认正式门禁拒绝未签名/未配置，本地验证需显式 -AllowUnsignedLocalTest）") ([ordered]@{
                localOut = $gateLocal.stdout.Trim(); localErr = $gateLocal.stderr.Trim()
                formalOut = $gateFormal.stdout.Trim(); formalErr = $gateFormal.stderr.Trim()
            })
    }
    catch {
        Add-Check 'formal_signing_gate_fail_closed' $false ("签名门禁预检查异常：$($_.Exception.Message)")
    }

    # 静态双语资源核对：ChineseSimplified.isl 与 Inno Default.isl 键集合完整一致且含中文欢迎/卸载文案。
    try {
        $islPath = Join-Path $PSScriptRoot 'ChineseSimplified.isl'
        $issPath = Join-Path $PSScriptRoot 'runba.iss'
        $defaultIsl = Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\Default.isl'
        $keyPattern = '^[A-Za-z][A-Za-z0-9]*='
        $cnLines = Get-Content -LiteralPath $islPath -Encoding UTF8
        $cnKeys = @($cnLines | Where-Object { $_ -match $keyPattern } | ForEach-Object { ($_ -split '=', 2)[0] })
        $dupKeys = @($cnKeys | Group-Object | Where-Object { $_.Count -gt 1 } | ForEach-Object { $_.Name })
        $parityOk = $true
        $defaultKeyCount = 0
        if (Test-Path -LiteralPath $defaultIsl -PathType Leaf) {
            $defaultKeys = @(Get-Content -LiteralPath $defaultIsl -Encoding UTF8 | Where-Object { $_ -match $keyPattern } | ForEach-Object { ($_ -split '=', 2)[0] })
            $defaultKeyCount = $defaultKeys.Count
            $missingKeys = @($defaultKeys | Where-Object { $cnKeys -notcontains $_ })
            $extraKeys = @($cnKeys | Where-Object { $defaultKeys -notcontains $_ })
            $parityOk = ($missingKeys.Count -eq 0) -and ($extraKeys.Count -eq 0)
        }
        $issText = Get-Content -LiteralPath $issPath -Raw -Encoding UTF8
        $bilingualOk = $parityOk -and ($dupKeys.Count -eq 0) -and ($cnKeys.Count -gt 200) -and
            ($issText -match 'MessagesFile:\s*"ChineseSimplified\.isl"') -and ($issText -match 'MessagesFile:\s*"compiler:Default\.isl"') -and
            ($cnLines -match '欢迎使用 \[name\] 安装向导').Count -gt 0
        Add-Check 'bilingual_installer_assets' $bilingualOk (
            "ChineseSimplified.isl keys=$($cnKeys.Count) defaultKeys=$defaultKeyCount parity=$parityOk duplicates=$($dupKeys.Count)；英语 + 简体中文双语模板与自定义文案存在") ([ordered]@{
                chineseKeyCount = $cnKeys.Count
                defaultKeyCount = $defaultKeyCount
                parity = $parityOk
                duplicateKeys = $dupKeys
            })
    }
    catch {
        Add-Check 'bilingual_installer_assets' $false ("静态双语资源核对失败：$($_.Exception.Message)")
    }

    # 校验 ZIP 条目与内部 SHA256SUMS 并安全解压到带空格临时目录。
    $portableDir = Join-Path $script:RunRoot 'portable dir'
    $zipChecksOk = $false
    $zipDetail = ''
    try {
        Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop
        $expectedEntries = @('runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe', 'Runba.portable', 'README.txt', 'SHA256SUMS.txt')
        $zipEntries = @()
        $stream = [System.IO.File]::Open($zipPath, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
        try {
            $archive = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Read, $false)
            try {
                foreach ($entry in $archive.Entries) {
                    $name = $entry.FullName
                    if ([string]::IsNullOrWhiteSpace($name) -or $name.StartsWith('/') -or $name.StartsWith('\') -or
                        $name.Contains('\') -or $name.Contains(':') -or $name.Contains('..') -or $name -notmatch '^[A-Za-z0-9._-]+$') {
                        throw "ZIP 条目含越界或未允许字符：$name"
                    }
                    $zipEntries += $name
                }
            }
            finally { $archive.Dispose() }
        }
        finally { $stream.Dispose() }
        $entryListOk = (@($zipEntries | Sort-Object) -join ',') -eq (@($expectedEntries | Sort-Object) -join ',')
        Expand-RunbaZipSafe -ZipPath $zipPath -Destination $portableDir
        $extractedOk = $true
        foreach ($name in $expectedEntries) {
            if (-not (Test-Path -LiteralPath (Join-Path $portableDir $name) -PathType Leaf)) { $extractedOk = $false }
        }
        $innerSumsPath = Join-Path $portableDir 'SHA256SUMS.txt'
        $innerOk = $true
        if (Test-Path -LiteralPath $innerSumsPath -PathType Leaf) {
            foreach ($line in Get-Content -LiteralPath $innerSumsPath -Encoding UTF8) {
                $trim = $line.Trim()
                if ($trim -eq '') { continue }
                if ($trim -notmatch '^([0-9a-f]{64})  (.+)$') { $innerOk = $false; break }
                $hash = $Matches[1]
                $name = $Matches[2]
                $path = Join-Path $portableDir $name
                if ((-not (Test-Path -LiteralPath $path -PathType Leaf)) -or ((Get-Sha256Hex $path) -ne $hash)) { $innerOk = $false; break }
            }
        }
        else { $innerOk = $false }
        $payloadMatches = $true
        foreach ($name in $expectedPayload) {
            $extracted = Join-Path $portableDir $name
            $manifestBin = $manifest.binaries | Where-Object { $_.name -eq $name } | Select-Object -First 1
            if ((-not (Test-Path -LiteralPath $extracted -PathType Leaf)) -or ((Get-Sha256Hex $extracted) -ne $manifestBin.sha256)) {
                $payloadMatches = $false
            }
        }
        $portableMarkerPath = Join-Path $portableDir 'Runba.portable'
        $markerAttrs = (Get-Item -LiteralPath $portableMarkerPath -Force).Attributes
        $markerEmpty = (Test-Path -LiteralPath $portableMarkerPath -PathType Leaf) -and ((Get-Item -LiteralPath $portableMarkerPath -Force).Length -eq 0) -and (($markerAttrs -band [IO.FileAttributes]::ReparsePoint) -eq 0)
        $noPortableCmd = -not (Test-Path -LiteralPath (Join-Path $portableDir 'Runba.cmd'))
        $readmeText = Get-Content -LiteralPath (Join-Path $portableDir 'README.txt') -Raw -Encoding UTF8
        $readmeOk = ($readmeText -match 'Runba\.portable') -and ($readmeText -match '尚未配置') -and ($readmeText -match 'official-id-takeover') -and ($readmeText -match 'data\\runba-production') -and ($readmeText -notmatch 'Runba\.cmd')
        $zipChecksOk = $entryListOk -and $extractedOk -and $innerOk -and $payloadMatches -and $markerEmpty -and $noPortableCmd -and $readmeOk
        $zipDetail = "entries=$($zipEntries.Count) exact=$entryListOk extracted=$extractedOk innerSums=$innerOk payloadHashes=$payloadMatches markerEmpty=$markerEmpty noRunbaCmd=$noPortableCmd readme=$readmeOk"
    }
    catch {
        $zipDetail = "ZIP 校验失败：$($_.Exception.Message)"
    }
    Add-Check 'portable_zip_entries_hashes_and_safe_extract' $zipChecksOk $zipDetail

    # 反向 ZIP 测试：恶意 ../ 条目被拒绝且目标目录清理；截断 ZIP 解压失败也清理半成品。
    $negZipOk = $false
    $negZipDetail = ''
    try {
        $evilZip = Join-Path $script:RunRoot 'malicious-traversal.zip'
        New-ZipForNegativeTest -ZipPath $evilZip -Mode 'traversal'
        $evilDest = Join-Path $script:RunRoot 'evil-extract'
        $evilRejected = $false
        try { Expand-RunbaZipSafe -ZipPath $evilZip -Destination $evilDest }
        catch { $evilRejected = $true }
        $escapePath = Join-Path $script:RunRoot 'escape.txt'
        $truncatedZip = Join-Path $script:RunRoot 'truncated.zip'
        $bytes = [System.IO.File]::ReadAllBytes($zipPath)
        $partial = $bytes[0..([Math]::Min(4095, $bytes.Length - 1))]
        [System.IO.File]::WriteAllBytes($truncatedZip, $partial)
        $truncDest = Join-Path $script:RunRoot 'truncated-extract'
        $truncRejected = $false
        try { Expand-RunbaZipSafe -ZipPath $truncatedZip -Destination $truncDest }
        catch { $truncRejected = $true }
        $negZipOk = $evilRejected -and (-not (Test-Path -LiteralPath $escapePath)) -and (-not (Test-Path -LiteralPath $evilDest)) -and
            $truncRejected -and (-not (Test-Path -LiteralPath $truncDest))
        $negZipDetail = "traversalRejected=$evilRejected escapedFileExists=$(Test-Path -LiteralPath $escapePath) evilDestCleaned=$(-not (Test-Path -LiteralPath $evilDest)) truncatedRejected=$truncRejected truncatedDestCleaned=$(-not (Test-Path -LiteralPath $truncDest))"
    }
    catch {
        $negZipDetail = "反向 ZIP 测试异常：$($_.Exception.Message)"
    }
    Add-Check 'zip_traversal_rejected_and_corruption_recovered' $negZipOk $negZipDetail

    # 运行时资源依赖：解析三件 PE 导入表并核对系统 DLL，再用仅含三件的空目录执行冒烟/worker/桥。
    $runtimeOk = $false
    $runtimeEvidence = [ordered]@{}
    try {
        $allImports = [ordered]@{}
        $unresolved = @()
        $system32 = Join-Path $env:SystemRoot 'System32'
        foreach ($name in $expectedPayload) {
            $exe = Join-Path $portableDir $name
            $imports = @([RunbaP24.PeInspector]::GetImports($exe))
            $allImports[$name] = $imports
            foreach ($dll in $imports) {
                if ($dll -match '^(api-ms-win-|ext-ms-win-)') { continue }
                if (-not (Test-Path -LiteralPath (Join-Path $system32 $dll) -PathType Leaf)) {
                    $unresolved += "$name->$dll"
                }
            }
        }
        $runtimeOnly = Join-Path $script:RunRoot 'runtime-only'
        New-Item -ItemType Directory -Path $runtimeOnly | Out-Null
        foreach ($name in $expectedPayload) {
            Copy-Item -LiteralPath (Join-Path $portableDir $name) -Destination (Join-Path $runtimeOnly $name) -Force
        }
        $smokeTemp = Join-Path $script:RunRoot 'smoke-temp'
        New-Item -ItemType Directory -Path $smokeTemp -Force | Out-Null
        $versionResult = Invoke-ProcessCapture -FilePath (Join-Path $runtimeOnly 'runba.exe') -Arguments @('--version') -TimeoutMs 15000 -EnvOverrides @{ TEMP = $smokeTemp; TMP = $smokeTemp } -WorkingDirectory $runtimeOnly
        $smokeResult = Invoke-ProcessCapture -FilePath (Join-Path $runtimeOnly 'runba.exe') -Arguments @('--smoke') -TimeoutMs 30000 -EnvOverrides @{ TEMP = $smokeTemp; TMP = $smokeTemp } -WorkingDirectory $runtimeOnly
        $smokeOk = $false
        $smokeDetail = ''
        if ($smokeResult.exitCode -eq 0) {
            try {
                $smokeJson = $smokeResult.stdout | ConvertFrom-Json
                $allPassed = ($smokeJson.status -eq 'ok') -and (@($smokeJson.checks | Where-Object { -not $_.passed }).Count -eq 0)
                $smokeOk = $allPassed
                $smokeDetail = "status=$($smokeJson.status) checks=$(@($smokeJson.checks).Count) allPassed=$allPassed"
            }
            catch { $smokeDetail = "smoke JSON 解析失败：$($_.Exception.Message)" }
        }
        else { $smokeDetail = "smoke exit=$($smokeResult.exitCode) err=$($smokeResult.stderr.Trim())" }
        $worker = [System.Diagnostics.ProcessStartInfo]::new()
        $worker.FileName = Join-Path $runtimeOnly 'runba-script-worker.exe'
        $worker.UseShellExecute = $false
        $worker.CreateNoWindow = $true
        $worker.RedirectStandardInput = $true
        $worker.RedirectStandardOutput = $true
        $worker.RedirectStandardError = $true
        $workerProcess = [System.Diagnostics.Process]::Start($worker)
        $workerProcess.StandardInput.Close()
        $workerExited = $workerProcess.WaitForExit(10000)
        $workerExit = if ($workerExited) { $workerProcess.ExitCode } else { -1 }
        if (-not $workerExited) { try { $workerProcess.Kill($true) } catch { } }
        $workerProcess.Dispose()
        $bridgeRoot = Join-Path $script:RunRoot 'bridge-root'
        New-Item -ItemType Directory -Path $bridgeRoot | Out-Null
        $bridgePsi = [System.Diagnostics.ProcessStartInfo]::new()
        $bridgePsi.FileName = Join-Path $runtimeOnly 'runba-plugin-host.exe'
        foreach ($a in @('plugin-bridge', '--isolated-root', $bridgeRoot)) { $bridgePsi.ArgumentList.Add($a) }
        $bridgePsi.UseShellExecute = $false
        $bridgePsi.CreateNoWindow = $true
        $bridgePsi.RedirectStandardInput = $true
        $bridgePsi.RedirectStandardOutput = $true
        $bridgePsi.RedirectStandardError = $true
        $bridgeProcess = [System.Diagnostics.Process]::Start($bridgePsi)
        $bridgeProcess.StandardInput.WriteLine('{"id":"verify-shutdown","action":"shutdown"}')
        $bridgeProcess.StandardInput.Close()
        $bridgeOutTask = $bridgeProcess.StandardOutput.ReadToEndAsync()
        $bridgeErrTask = $bridgeProcess.StandardError.ReadToEndAsync()
        $bridgeExited = $bridgeProcess.WaitForExit(15000)
        $bridgeExit = if ($bridgeExited) { $bridgeProcess.ExitCode } else { -1 }
        $bridgeOut = if ($bridgeExited) { $bridgeOutTask.GetAwaiter().GetResult() } else { '' }
        $bridgeErr = if ($bridgeExited) { $bridgeErrTask.GetAwaiter().GetResult() } else { '' }
        if (-not $bridgeExited) { try { $bridgeProcess.Kill($true) } catch { } }
        $bridgeProcess.Dispose()
        $bridgeOk = $bridgeExit -eq 0
        if ($bridgeOk) {
            try {
                $bridgeJson = ($bridgeOut.Trim() -split "`r?`n")[0] | ConvertFrom-Json
                $bridgeOk = ($bridgeJson.id -eq 'verify-shutdown') -and ($bridgeJson.ok -eq $true) -and ($bridgeJson.result.stopped -eq $true)
            }
            catch { $bridgeOk = $false }
        }
        $versionOk = ($versionResult.exitCode -eq 0) -and ($versionResult.stdout.Trim() -eq "runba $Version")
        $runtimeOk = ($unresolved.Count -eq 0) -and $versionOk -and $smokeOk -and ($workerExited -and $workerExit -eq 0) -and $bridgeOk
        $runtimeEvidence = [ordered]@{
            imports = $allImports
            unresolved = $unresolved
            version = $versionResult.stdout.Trim()
            smoke = $smokeDetail
            workerExit = $workerExit
            workerExited = $workerExited
            bridgeExit = $bridgeExit
            bridgeStdout = $bridgeOut.Trim()
            bridgeStderr = $bridgeErr.Trim()
            runtimeOnlyFiles = @(Get-ChildItem -LiteralPath $runtimeOnly -Force | Select-Object -ExpandProperty Name)
        }
        Add-Check 'runtime_resources_and_isolated_dependencies' $runtimeOk (
            "imports=$(@($allImports.Values | ForEach-Object { $_.Count } | Measure-Object -Sum).Sum) unresolved=$($unresolved.Count) version=$versionOk smoke=$smokeDetail workerExit=$workerExit bridgeOk=$bridgeOk") $runtimeEvidence
    }
    catch {
        Add-Check 'runtime_resources_and_isolated_dependencies' $false ("运行时依赖核对失败：$($_.Exception.Message)")
    }

    # 创建私有后台桌面；后续真实窗口仅在此桌面创建，不切换当前桌面。
    $desktopName = 'RunbaP24w-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $script:Desktop = [RunbaP24.Native]::CreatePrivateDesktop($desktopName)
    Write-Step "私有桌面已创建：$desktopName；当前桌面保持 $($script:CurrentDesktopBefore)"
    $profileSuffix = [DateTime]::UtcNow.ToString('yyyyMMddHHmmss') + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 6)
    $hostReports = [System.Collections.Generic.List[object]]::new()

    # 便携入口与真实启动验收：由 exe 同级空普通文件 Runba.portable 触发，不再使用 Runba.cmd 或环境覆盖。
    # 当前旧 Release 缺少 P24h 便携标记支持时禁止真实便携运行，只记录 pending，等待主控重编 Release 后复跑。
    $portableExe = Join-Path $portableDir 'runba.exe'
    $portableHasFeature = $false
    if (Test-Path -LiteralPath $portableExe -PathType Leaf) {
        $binaryBytes = [System.IO.File]::ReadAllBytes($portableExe)
        $binaryAscii = [System.Text.Encoding]::ASCII.GetString($binaryBytes)
        $portableHasFeature = $binaryAscii.Contains('Runba.portable')
    }
    if (-not $portableHasFeature) {
        $pendingRecord = [ordered]@{
            id = 'portable_fresh_zero_plugins_production_data_root'
            reason = '当前 Release runba.exe 尚未包含 P24h 的 Runba.portable 便携支持；按派工要求禁止运行真实便携启动，待主控重编 Release 后复跑此项。'
            preparedEntry = [ordered]@{
                marker = 'Runba.portable'
                expectedDataRoot = '<extracted>/data/runba-production'
                expectedLayout = @('config', 'data', 'cache', 'logs')
                zipMarkerVerified = $zipChecksOk
            }
        }
        $script:Pending.Add($pendingRecord)
        Write-Host "[PENDING] portable_fresh_zero_plugins_production_data_root - $($pendingRecord.reason)"
    }
    else {
        try {
            $portableVersion = Invoke-ProcessCapture -FilePath $portableExe -Arguments @('--version') -TimeoutMs 15000 -WorkingDirectory $portableDir
            $portableVersionOk = ($portableVersion.exitCode -eq 0) -and ($portableVersion.stdout.Trim() -eq "runba $Version")
            $portableProfile = "p24w-portable-$profileSuffix"
            $portableShortcut = 'Ctrl+Alt+Shift+F8'
            $portableOut = Join-Path $script:RunRoot 'logs\portable-stdout.log'
            $portableErr = Join-Path $script:RunRoot 'logs\portable-stderr.log'
            $sentinelAppData = Join-Path $script:RunRoot 'portable-appdata-sentinel'
            $sentinelRoaming = Join-Path $sentinelAppData 'Roaming'
            $sentinelLocal = Join-Path $sentinelAppData 'Local'
            New-Item -ItemType Directory -Path $sentinelRoaming, $sentinelLocal -Force | Out-Null
            $portableHost = Launch-OnDesktopWithEnv -Desktop $desktopName -ExePath $portableExe -Arguments @('start', '--profile', $portableProfile, '--shortcut', $portableShortcut, '--hidden') -WorkingDirectory $portableDir -StdoutPath $portableOut -StderrPath $portableErr -EnvOverrides @{ APPDATA = $sentinelRoaming; LOCALAPPDATA = $sentinelLocal; TEMP = $script:RunRoot; TMP = $script:RunRoot }
            $script:Hosts.Add($portableHost)
            $portableStatus = Wait-RunbaStatus -RunbaExe $portableExe -Profile $portableProfile -TimeoutSeconds 25
            $productionRoot = Join-Path (Join-Path $portableDir 'data') 'runba-production'
            $portableLayoutOk = (Test-Path -LiteralPath (Join-Path $productionRoot 'config') -PathType Container) -and
                (Test-Path -LiteralPath (Join-Path $productionRoot 'data') -PathType Container) -and
                (Test-Path -LiteralPath (Join-Path $productionRoot 'data\runba.sqlite3') -PathType Leaf) -and
                (Test-Path -LiteralPath (Join-Path $productionRoot 'cache') -PathType Container) -and
                (Test-Path -LiteralPath (Join-Path $productionRoot 'logs') -PathType Container)
            $portableTestNamespace = @(Get-ChildItem -LiteralPath $portableDir -Recurse -Force -Directory -Filter 'runba-test' -ErrorAction SilentlyContinue)
            $sentinelRoamRunba = Join-Path $sentinelRoaming 'Runba'
            $sentinelLocalRunba = Join-Path $sentinelLocal 'Runba'
            $sentinelUntouched = (-not (Test-Path -LiteralPath $sentinelRoamRunba)) -and (-not (Test-Path -LiteralPath $sentinelLocalRunba)) -and
                (@(Get-ChildItem -LiteralPath $sentinelAppData -Recurse -Force -File -ErrorAction SilentlyContinue).Count -eq 0)
            $portableMarkerStillEmpty = (Test-Path -LiteralPath (Join-Path $portableDir 'Runba.portable') -PathType Leaf) -and
                ((Get-Item -LiteralPath (Join-Path $portableDir 'Runba.portable') -Force).Length -eq 0)
            $portableZero = Test-ZeroPluginsData -DataDir (Join-Path $productionRoot 'data')
            $portableStop = if ($portableStatus.ok) { Stop-RunbaHost -HostHandle $portableHost -RunbaExe $portableExe -Profile $portableProfile } else { $null }
            if (-not $portableStatus.ok) {
                Stop-RunbaHost -HostHandle $portableHost -RunbaExe $portableExe -Profile $portableProfile | Out-Null
            }
            $portableStopExited = ($null -ne $portableStop) -and $portableStop.processExited
            $portableStopPids = if ($null -ne $portableStop) { @($portableStop.residualJobPids).Count } else { -1 }
            $portableStopClosed = ($null -ne $portableStop) -and $portableStop.handlesClosed
            $portableOk = $portableVersionOk -and $portableStatus.ok -and $portableLayoutOk -and ($portableTestNamespace.Count -eq 0) -and $portableZero.ok -and
                $sentinelUntouched -and $portableMarkerStillEmpty -and $portableStopExited -and ($portableStopPids -eq 0) -and $portableStopClosed
            $portableDetail = "markerFeature=$portableHasFeature version=$portableVersionOk statusOk=$($portableStatus.ok) layout=$portableLayoutOk zeroPlugins=$($portableZero.ok) sentinelUntouched=$sentinelUntouched testNamespace=$($portableTestNamespace.Count) exit=$portableStopExited residualJobPids=$portableStopPids"
            $hostReports.Add([ordered]@{
                mode = 'portable-marker'
                profile = $portableProfile
                dataRoot = $productionRoot
                status = $portableStatus.status
                stop = $portableStop
                stdoutTail = Read-LogTail $portableOut
                stderrTail = Read-LogTail $portableErr
            })
            Add-Check 'portable_fresh_zero_plugins_production_data_root' $portableOk $portableDetail ([ordered]@{
                marker = 'Runba.portable'
                dataRoot = $productionRoot
                sentinelAppData = $sentinelAppData
                layout = [ordered]@{ config = (Join-Path $productionRoot 'config'); data = (Join-Path $productionRoot 'data'); cache = (Join-Path $productionRoot 'cache'); logs = (Join-Path $productionRoot 'logs') }
                zeroPlugins = $portableZero.details
                stop = $portableStop
            })
        }
        catch {
            Add-Check 'portable_fresh_zero_plugins_production_data_root' $false ("便携包首次启动验收失败：$($_.Exception.Message)")
        }
    }

    # 安装包通用调用：测试模式统一传入临时 TEMP、/TESTMODE=1、/TESTDATA=<相对 TEMP 子目录>，输出独立日志。
    function Invoke-InstallerTestMode {
        param([string]$SetupExe, [string]$InstallDir, [string]$LogName, [string]$TestDataRel, [string[]]$ExtraArgs = @(), [int]$TimeoutMs = 180000)
        $log = Join-Path $script:RunRoot "logs\$LogName"
        $argList = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/SP-', "/DIR=$InstallDir", '/TESTMODE=1', "/TESTDATA=$TestDataRel", "/LOG=$log") + $ExtraArgs
        $result = Invoke-ProcessCapture -FilePath $SetupExe -Arguments $argList -TimeoutMs $TimeoutMs -EnvOverrides @{ TEMP = $script:RunRoot; TMP = $script:RunRoot }
        return [pscustomobject]@{ exitCode = $result.exitCode; stdout = $result.stdout; stderr = $result.stderr; log = $log }
    }

    # 卸载器通用调用：测试模式 + 相同 TEMP；可选 /CLEARDATA=1；不传交互开关，全部静默。
    function Invoke-UninstallerTestMode {
        param([string]$InstallDir, [string]$LogName, [switch]$ClearData, [int]$TimeoutMs = 120000)
        $unins = Join-Path $InstallDir 'unins000.exe'
        if (-not (Test-Path -LiteralPath $unins -PathType Leaf)) { throw "卸载器不存在：$unins" }
        $log = Join-Path $script:RunRoot "logs\$LogName"
        $argList = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/TESTMODE=1')
        if ($ClearData) { $argList += '/CLEARDATA=1' }
        $argList += "/LOG=$log"
        $result = Invoke-ProcessCapture -FilePath $unins -Arguments $argList -TimeoutMs $TimeoutMs -EnvOverrides @{ TEMP = $script:RunRoot; TMP = $script:RunRoot }
        return [pscustomobject]@{ exitCode = $result.exitCode; stdout = $result.stdout; stderr = $result.stderr; log = $log }
    }

    # 等待文件系统状态稳定，避免 Inno 卸载器两阶段退出造成偶发误判。
    function Wait-Until {
        param([scriptblock]$Condition, [int]$TimeoutMs = 15000)
        $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMs)
        while ([DateTime]::UtcNow -lt $deadline) {
            if (& $Condition) { return $true }
            Start-Sleep -Milliseconds 200
        }
        return (& $Condition)
    }

    # 读取并校验 v2 测试安装证明（绑定安装时 TEMP、专属隔离根与标识），返回绑定数据根；任何损坏返回 ok=false。
    function Read-TestProof {
        param([string]$InstallDir, [string]$ExpectedDataRel = '')
        $markerPath = Join-Path $InstallDir '.runba-install-mode'
        $result = [pscustomobject]@{ ok = $false; testTemp = ''; testRoot = ''; testId = ''; testDataRel = ''; basePath = '' }
        if (-not (Test-Path -LiteralPath $markerPath -PathType Leaf)) { return $result }
        $lines = @(Get-Content -LiteralPath $markerPath -Encoding UTF8)
        if ($lines.Count -ne 6) { return $result }
        if ($lines[0] -ne 'RUNBA_MODE_PROOF=2' -or $lines[1] -ne 'MODE=TEST') { return $result }
        if (-not $lines[2].StartsWith('TESTTEMP=') -or -not $lines[3].StartsWith('TESTROOT=') -or -not $lines[4].StartsWith('TESTID=') -or -not $lines[5].StartsWith('TESTDATA=')) { return $result }
        $testTemp = [System.IO.Path]::GetFullPath($lines[2].Substring(9)).TrimEnd('\')
        $testRoot = [System.IO.Path]::GetFullPath($lines[3].Substring(9)).TrimEnd('\')
        $testId = $lines[4].Substring(7)
        $testDataRel = $lines[5].Substring(9)
        if ($testId -notmatch '^[A-Za-z0-9_-]{1,64}$' -or $testDataRel -notmatch '^[A-Za-z0-9_.-]+(\\[A-Za-z0-9_.-]+)*$' -or $testDataRel -match '(^|\\)\.\.?(\\|$)') { return $result }
        if ([System.IO.Path]::GetDirectoryName($testRoot) -ine $testTemp) { return $result }
        if ([System.IO.Path]::GetFileName($testRoot) -ine "runba-isolated-$testId") { return $result }
        if (-not (Test-Path -LiteralPath $testRoot -PathType Container)) { return $result }
        $idPath = Join-Path $testRoot '.runba-isolation-id'
        if (-not (Test-Path -LiteralPath $idPath -PathType Leaf)) { return $result }
        $idLines = @(Get-Content -LiteralPath $idPath -Encoding UTF8)
        if ($idLines.Count -ne 2 -or $idLines[0] -ne 'RUNBA_ISOLATION_ID=2' -or $idLines[1] -ne "TOKEN=$testId") { return $result }
        if ($ExpectedDataRel -ne '' -and $testDataRel -ne $ExpectedDataRel) { return $result }
        $result.ok = $true
        $result.testTemp = $testTemp
        $result.testRoot = $testRoot
        $result.testId = $testId
        $result.testDataRel = $testDataRel
        $result.basePath = Join-Path $testRoot $testDataRel
        return $result
    }

    # 已安装文件集合校验：只允许固定载荷/卸载器/README/图标与 v2 绑定测试证明。
    function Test-InstalledFileSet {
        param([string]$InstallDir, [string]$TestDataRel)
        $expected = @(
            'runba.exe', 'runba-script-worker.exe', 'runba-plugin-host.exe', 'README.txt', 'Runba.ico',
            'unins000.exe', 'unins000.dat', '.runba-install-mode'
        )
        $actual = @(Get-ChildItem -LiteralPath $InstallDir -Force | Select-Object -ExpandProperty Name)
        $missing = @($expected | Where-Object { $actual -notcontains $_ })
        $extra = @($actual | Where-Object { $expected -notcontains $_ })
        $proof = Read-TestProof -InstallDir $InstallDir -ExpectedDataRel $TestDataRel
        $markerOk = $proof.ok
        return [pscustomobject]@{ ok = ($missing.Count -eq 0) -and ($extra.Count -eq 0) -and $markerOk; missing = $missing; extra = $extra; markerOk = $markerOk; actual = @($actual | Sort-Object); proof = $proof }
    }

    # 已安装运行程序在生产数据目录重定向下首次启动：走真实 Production 环境与真实系统端口，零插件。
    function Test-InstalledFirstRun {
        param([string]$InstallDir, [string]$AppDataRoot, [string]$Profile, [string]$Shortcut)
        $exe = Join-Path $InstallDir 'runba.exe'
        $appDataRoot = $AppDataRoot
        $roaming = Join-Path $appDataRoot 'Roaming'
        $local = Join-Path $appDataRoot 'Local'
        $stdout = Join-Path $script:RunRoot ("logs\$Profile-stdout.log")
        $stderr = Join-Path $script:RunRoot ("logs\$Profile-stderr.log")
        $hostProc = Launch-OnDesktopWithEnv -Desktop $desktopName -ExePath $exe -Arguments @('start', '--profile', $Profile, '--shortcut', $Shortcut, '--hidden') -WorkingDirectory $InstallDir -StdoutPath $stdout -StderrPath $stderr -EnvOverrides @{ APPDATA = $roaming; LOCALAPPDATA = $local; TEMP = $script:RunRoot; TMP = $script:RunRoot }
        $script:Hosts.Add($hostProc)
        $status = Wait-RunbaStatus -RunbaExe $exe -Profile $Profile -TimeoutSeconds 25
        $roamRunba = Join-Path $roaming 'Runba'
        $localRunba = Join-Path $local 'Runba'
        $layoutOk = (Test-Path -LiteralPath (Join-Path $roamRunba 'config') -PathType Container) -and
            (Test-Path -LiteralPath (Join-Path $roamRunba 'data') -PathType Container) -and
            (Test-Path -LiteralPath (Join-Path $roamRunba 'data\runba.sqlite3') -PathType Leaf) -and
            (Test-Path -LiteralPath (Join-Path $localRunba 'cache') -PathType Container) -and
            (Test-Path -LiteralPath (Join-Path $localRunba 'logs') -PathType Container)
        $testNamespace = @(Get-ChildItem -LiteralPath $appDataRoot -Recurse -Force -Directory -Filter 'runba-test' -ErrorAction SilentlyContinue)
        $zero = Test-ZeroPluginsData -DataDir (Join-Path $roamRunba 'data')
        $stop = $null
        if ($status.ok) {
            $stop = Stop-RunbaHost -HostHandle $hostProc -RunbaExe $exe -Profile $Profile
        }
        else {
            Stop-RunbaHost -HostHandle $hostProc -RunbaExe $exe -Profile $Profile | Out-Null
        }
        $ok = $status.ok -and $layoutOk -and ($testNamespace.Count -eq 0) -and $zero.ok -and ($null -ne $stop) -and
            $stop.processExited -and ($stop.residualJobPids.Count -eq 0) -and $stop.handlesClosed
        return [pscustomobject]@{
            ok = $ok
            status = $status
            stop = $stop
            layoutOk = $layoutOk
            zero = $zero
            testNamespace = $testNamespace.Count
            roamingRunba = $roamRunba
            localRunba = $localRunba
            stdoutTail = Read-LogTail $stdout
            stderrTail = Read-LogTail $stderr
        }
    }

    # 主安装场景：全新安装、真实首次启动（Production 数据根重定向）、同版本覆盖与锁恢复、卸载保留/清数据。
    $instMain = Join-Path $script:RunRoot 'inst-main'
    $mainDataRel = 'appdata-main'
    $mainDataRoot = Join-Path $script:RunRoot $mainDataRel
    $freshInstall = $null
    try {
        $freshInstall = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $instMain -LogName 'setup-main-fresh.log' -TestDataRel $mainDataRel
        $installedSet = if (Test-Path -LiteralPath $instMain -PathType Container) { Test-InstalledFileSet -InstallDir $instMain -TestDataRel $mainDataRel } else { $null }
        $installedHashesOk = $false
        if ($null -ne $installedSet -and $installedSet.ok) {
            $installedHashesOk = $true
            foreach ($name in $expectedPayload) {
                $manifestBin = $manifest.binaries | Where-Object { $_.name -eq $name } | Select-Object -First 1
                if ((Get-Sha256Hex (Join-Path $instMain $name)) -ne $manifestBin.sha256) { $installedHashesOk = $false }
            }
        }
        $setupLogText = Read-InnoLog $freshInstall.log
        $setupSkippedSystem = ($setupLogText -notmatch 'Creating shortcuts\.\.\.') -and ($setupLogText -notmatch 'Creating registry entries\.\.\.')
        $regAfterFresh = [ordered]@{
            uninstallKeyExists = Test-Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1'
            softwareKeyExists = Test-Path 'HKCU:\Software\Runba'
        }
        $freshOk = ($freshInstall.exitCode -eq 0) -and ($null -ne $installedSet) -and $installedSet.ok -and $installedHashesOk -and
            $setupSkippedSystem -and (-not $regAfterFresh.uninstallKeyExists) -and (-not $regAfterFresh.softwareKeyExists)
        Add-Check 'installer_fresh_install_test_mode' $freshOk (
            "exit=$($freshInstall.exitCode) fileSet=$($installedSet.ok) hashes=$installedHashesOk testModeLogNoSystemIntegration=$setupSkippedSystem registryUnchanged=$((-not $regAfterFresh.uninstallKeyExists) -and (-not $regAfterFresh.softwareKeyExists))") ([ordered]@{
                installDir = $instMain
                files = if ($null -ne $installedSet) { $installedSet.actual } else { @() }
                markerOk = if ($null -ne $installedSet) { $installedSet.markerOk } else { $false }
                registryAfter = $regAfterFresh
                setupLogTail = Read-LogTail $freshInstall.log
            })
        if (-not $freshOk) { throw '测试模式安装未通过基本校验，后续依赖场景终止' }
        $mainDataRoot = $installedSet.proof.basePath

        $mainProfile = "p24w-main-$profileSuffix"
        $mainRun = Test-InstalledFirstRun -InstallDir $instMain -AppDataRoot $mainDataRoot -Profile $mainProfile -Shortcut 'Ctrl+Alt+Shift+F9'
        $mainStopExited = ($null -ne $mainRun.stop) -and $mainRun.stop.processExited
        $mainStopPids = if ($null -ne $mainRun.stop) { @($mainRun.stop.residualJobPids).Count } else { -1 }
        Add-Check 'installed_fresh_zero_plugins_production_data_root' $mainRun.ok (
            "statusOk=$($mainRun.status.ok) layout=$($mainRun.layoutOk) zeroPlugins=$($mainRun.zero.ok) testNamespace=$($mainRun.testNamespace) stopExited=$mainStopExited residualJobPids=$mainStopPids") ([ordered]@{
                dataRoot = $mainDataRoot
                layout = [ordered]@{ roaming = $mainRun.roamingRunba; local = $mainRun.localRunba }
                zeroPlugins = $mainRun.zero.details
                status = $mainRun.status.status
                stop = $mainRun.stop
            })
        if (-not $mainRun.ok) { throw '已安装程序首次启动验收失败，后续数据保真场景终止' }

        $mainDataSnapshotBefore = Get-TreeSnapshot (Join-Path $mainDataRoot 'Roaming\Runba')
        $mainLocalSnapshotBefore = Get-TreeSnapshot (Join-Path $mainDataRoot 'Local\Runba')

        # 覆盖安装遭遇运行中/锁定文件：预检拒绝，旧安装与数据保持完整；释放锁后重试成功且数据不变。
        $lockPath = Join-Path $instMain 'runba-script-worker.exe'
        $lockStream = [System.IO.File]::Open($lockPath, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
        $lockHashesBefore = @{}
        foreach ($name in ($expectedPayload + @('README.txt', 'Runba.ico', '.runba-install-mode'))) {
            $lockHashesBefore[$name] = Get-Sha256Hex (Join-Path $instMain $name)
        }
        try {
            $lockedUpgrade = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $instMain -LogName 'setup-main-locked-upgrade.log' -TestDataRel $mainDataRel
        }
        finally {
            $lockStream.Dispose()
        }
        $mainIntact = $true
        foreach ($name in $lockHashesBefore.Keys) {
            if ((Get-Sha256Hex (Join-Path $instMain $name)) -ne $lockHashesBefore[$name]) { $mainIntact = $false }
        }
        $snapAfterFail = Get-TreeSnapshot (Join-Path $mainDataRoot 'Roaming\Runba')
        $dataIntactAfterFail = ($snapAfterFail.digestText -eq $mainDataSnapshotBefore.digestText)
        Add-Check 'installer_locked_upgrade_aborts_without_damage' (($lockedUpgrade.exitCode -ne 0) -and $mainIntact -and $dataIntactAfterFail) (
            "lockedUpgradeExit=$($lockedUpgrade.exitCode) installIntact=$mainIntact dataIntact=$dataIntactAfterFail") ([ordered]@{ logTail = Read-LogTail $lockedUpgrade.log })

        $retryUpgrade = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $instMain -LogName 'setup-main-retry-upgrade.log' -TestDataRel $mainDataRel
        $snapAfterRetry = Get-TreeSnapshot (Join-Path $mainDataRoot 'Roaming\Runba')
        $dataIntactAfterRetry = ($snapAfterRetry.digestText -eq $mainDataSnapshotBefore.digestText)
        $retryHashesOk = $true
        foreach ($name in $expectedPayload) {
            $manifestBin = $manifest.binaries | Where-Object { $_.name -eq $name } | Select-Object -First 1
            if ((Test-Path -LiteralPath (Join-Path $instMain $name) -PathType Leaf) -and ((Get-Sha256Hex (Join-Path $instMain $name)) -ne $manifestBin.sha256)) { $retryHashesOk = $false }
        }
        Add-Check 'installer_overwrite_retry_recovers_and_preserves_data' (($retryUpgrade.exitCode -eq 0) -and $retryHashesOk -and $dataIntactAfterRetry) (
            "exit=$($retryUpgrade.exitCode) hashes=$retryHashesOk dataIntact=$dataIntactAfterRetry") ([ordered]@{ logTail = Read-LogTail $retryUpgrade.log })

        # 卸载遭遇锁定文件：中止并保留安装与数据；释放锁后正常卸载并默认保留数据。
        $unlockPath = Join-Path $instMain 'runba.exe'
        $unlockStream = [System.IO.File]::Open($unlockPath, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
        try {
            $lockedUninstall = Invoke-UninstallerTestMode -InstallDir $instMain -LogName 'uninstall-main-locked.log'
        }
        finally {
            $unlockStream.Dispose()
        }
        $lockedUninstallIntact = (Test-Path -LiteralPath (Join-Path $instMain 'runba.exe') -PathType Leaf) -and
            (Test-Path -LiteralPath (Join-Path $instMain 'unins000.exe') -PathType Leaf)
        $lockedUninstallFileSet = Test-InstalledFileSet -InstallDir $instMain -TestDataRel $mainDataRel
        $lockedUninstallDataIntact = ((Get-TreeSnapshot (Join-Path $mainDataRoot 'Roaming\Runba')).digestText -eq $mainDataSnapshotBefore.digestText)
        Add-Check 'uninstaller_locked_file_aborts_without_damage' (($lockedUninstall.exitCode -ne 0) -and $lockedUninstallIntact -and $lockedUninstallFileSet.ok -and $lockedUninstallDataIntact) (
            "exit=$($lockedUninstall.exitCode) installIntact=$lockedUninstallIntact fileSet=$($lockedUninstallFileSet.ok) dataIntact=$lockedUninstallDataIntact") ([ordered]@{ logTail = Read-LogTail $lockedUninstall.log })

        $preserveUninstall = Invoke-UninstallerTestMode -InstallDir $instMain -LogName 'uninstall-main-preserve.log'
        $removed = Wait-Until -Condition { -not (Test-Path -LiteralPath $instMain) } -TimeoutMs 15000
        $dataRoamAfter = Get-TreeSnapshot (Join-Path $mainDataRoot 'Roaming\Runba')
        $dataLocalAfter = Get-TreeSnapshot (Join-Path $mainDataRoot 'Local\Runba')
        $preserveDataOk = ($dataRoamAfter.digestText -eq $mainDataSnapshotBefore.digestText) -and ($dataLocalAfter.digestText -eq $mainLocalSnapshotBefore.digestText)
        Add-Check 'uninstaller_preserves_data_by_default' (($preserveUninstall.exitCode -eq 0) -and $removed -and $preserveDataOk) (
            "exit=$($preserveUninstall.exitCode) installRemoved=$removed dataRoamPreserved=$($dataRoamAfter.digestText -eq $mainDataSnapshotBefore.digestText) dataLocalPreserved=$($dataLocalAfter.digestText -eq $mainLocalSnapshotBefore.digestText)") ([ordered]@{
                logTail = Read-LogTail $preserveUninstall.log
                roamingFiles = $dataRoamAfter.count
                localFiles = $dataLocalAfter.count
            })

        # 重新安装后按 /CLEARDATA=1 卸载：新安装会建立新的绑定隔离根，先写入数据再验证只清除新绑定根内数据。
        $clearInstall = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $instMain -LogName 'setup-main-clear-relink.log' -TestDataRel $mainDataRel
        $clearOkInstall = ($clearInstall.exitCode -eq 0) -and (Test-Path -LiteralPath (Join-Path $instMain 'unins000.exe') -PathType Leaf)
        $clearDataRoot = ''
        if ($clearOkInstall) {
            $clearProof = Read-TestProof -InstallDir $instMain -ExpectedDataRel $mainDataRel
            if ($clearProof.ok) {
                $clearDataRoot = $clearProof.basePath
                New-Item -ItemType Directory -Path (Join-Path $clearDataRoot 'Roaming\Runba\data'), (Join-Path $clearDataRoot 'Local\Runba\logs') -Force | Out-Null
                Write-Utf8Text -Path (Join-Path $clearDataRoot 'Roaming\Runba\data\clear-sentinel.txt') -Text "clear`n"
                Write-Utf8Text -Path (Join-Path $clearDataRoot 'Local\Runba\logs\clear-sentinel.log') -Text "clear`n"
            }
            else { $clearOkInstall = $false }
        }
        $clearUninstall = if ($clearOkInstall) { Invoke-UninstallerTestMode -InstallDir $instMain -LogName 'uninstall-main-clear.log' -ClearData } else { $null }
        $clearRemoved = Wait-Until -Condition { -not (Test-Path -LiteralPath $instMain) } -TimeoutMs 15000
        $clearRoamGone = ($clearDataRoot -ne '') -and (-not (Test-Path -LiteralPath (Join-Path $clearDataRoot 'Roaming\Runba')))
        $clearLocalGone = ($clearDataRoot -ne '') -and (-not (Test-Path -LiteralPath (Join-Path $clearDataRoot 'Local\Runba')))
        Add-Check 'uninstaller_clear_data_when_requested' ($clearOkInstall -and $null -ne $clearUninstall -and ($clearUninstall.exitCode -eq 0) -and $clearRemoved -and $clearRoamGone -and $clearLocalGone) (
            "reinstall=$clearOkInstall exit=$(if ($null -ne $clearUninstall) { $clearUninstall.exitCode } else { 'n/a' }) installRemoved=$clearRemoved roamingRemoved=$clearRoamGone localRemoved=$clearLocalGone") ([ordered]@{
                logTail = if ($null -ne $clearUninstall) { Read-LogTail $clearUninstall.log } else { '' }
            })
    }
    catch {
        Add-Check 'main_install_lifecycle' $false ("主安装生命周期验收中断：$($_.Exception.Message)")
    }

    # 真实版本覆盖升级：用同一模板编译仅用于临时验收的 0.9.0 安装包（旧载荷 runba.exe 附加唯一字节以便区分），验证数据保留与卸载。
    $instUpgrade = Join-Path $script:RunRoot 'inst-upgrade'
    $upgradeDataRel = 'appdata-upgrade'
    $upgradeDataRoot = Join-Path $script:RunRoot $upgradeDataRel
    $prevSetup = $null
    $prevBinDir = Join-Path $script:RunRoot 'prev-bin'
    try {
        $iscc = Find-Iscc
        if ($iscc -eq '') { throw '找不到 ISCC.exe，无法构造旧版本升级测试包' }
        New-Item -ItemType Directory -Path $prevBinDir -Force | Out-Null
        foreach ($name in $expectedPayload) {
            Copy-Item -LiteralPath (Join-Path $portableDir $name) -Destination (Join-Path $prevBinDir $name) -Force
        }
        [System.IO.File]::AppendAllText((Join-Path $prevBinDir 'runba.exe'), "P24W2-PREV-0.9.0-MARKER`n", [System.Text.Encoding]::ASCII)
        $prevRunbaHash = Get-Sha256Hex (Join-Path $prevBinDir 'runba.exe')
        $finalRunbaHash = (Get-FileHash -LiteralPath (Join-Path $portableDir 'runba.exe') -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($prevRunbaHash -eq $finalRunbaHash) { throw '旧版本测试载荷未与最终载荷区分' }
        $prevOut = Join-Path $script:RunRoot 'prev-installer'
        $prevSetup = Build-PreviousInstaller -Iscc $iscc -IssPath (Join-Path $PSScriptRoot 'runba.iss') -SourceDir $prevBinDir -OutputDir $prevOut -OutputBase 'Runba-0.9.0-windows-x64-setup'
        $prevInstall = Invoke-InstallerTestMode -SetupExe $prevSetup -InstallDir $instUpgrade -LogName 'setup-upgrade-090.log' -TestDataRel $upgradeDataRel
        if ($prevInstall.exitCode -ne 0) { throw "0.9.0 测试安装失败：$($prevInstall.exitCode)" }
        $upgradeProofBefore = Read-TestProof -InstallDir $instUpgrade -ExpectedDataRel $upgradeDataRel
        if (-not $upgradeProofBefore.ok) { throw '0.9.0 测试安装证明未绑定专属隔离根' }
        $upgradeDataRoot = $upgradeProofBefore.basePath
        $prevDataDir = Join-Path $upgradeDataRoot 'Roaming\Runba\data'
        $prevLocalDir = Join-Path $upgradeDataRoot 'Local\Runba\logs'
        New-Item -ItemType Directory -Path $prevDataDir, $prevLocalDir -Force | Out-Null
        Write-Utf8Text -Path (Join-Path $prevDataDir 'upgrade-sentinel.txt') -Text "version=0.9.0`n"
        Write-Utf8Text -Path (Join-Path $prevLocalDir 'upgrade-sentinel.log') -Text "local=preserve`n"
        $upgradeSnapshotRoam = Get-TreeSnapshot (Join-Path $upgradeDataRoot 'Roaming\Runba')
        $upgradeSnapshotLocal = Get-TreeSnapshot (Join-Path $upgradeDataRoot 'Local\Runba')
        $upgradeInstall = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $instUpgrade -LogName 'setup-upgrade-100.log' -TestDataRel $upgradeDataRel
        $upgradeLog = Read-InnoLog $upgradeInstall.log
        $upgradeFiles = Test-InstalledFileSet -InstallDir $instUpgrade -TestDataRel $upgradeDataRel
        $upgradeProofAfter = if ($upgradeFiles.ok) { $upgradeFiles.proof } else { $null }
        $upgradeRootReused = ($null -ne $upgradeProofAfter) -and $upgradeProofAfter.ok -and ($upgradeProofAfter.testRoot -eq $upgradeProofBefore.testRoot) -and ($upgradeProofAfter.testId -eq $upgradeProofBefore.testId)
        $upgradeHashes = $true
        foreach ($name in $expectedPayload) {
            $manifestBin = $manifest.binaries | Where-Object { $_.name -eq $name } | Select-Object -First 1
            if ((Get-Sha256Hex (Join-Path $instUpgrade $name)) -ne $manifestBin.sha256) { $upgradeHashes = $false }
        }
        $upgradeRoamOk = ((Get-TreeSnapshot (Join-Path $upgradeDataRoot 'Roaming\Runba')).digestText -eq $upgradeSnapshotRoam.digestText)
        $upgradeLocalOk = ((Get-TreeSnapshot (Join-Path $upgradeDataRoot 'Local\Runba')).digestText -eq $upgradeSnapshotLocal.digestText)
        $upgradeUninstall = Invoke-UninstallerTestMode -InstallDir $instUpgrade -LogName 'uninstall-upgrade-preserve.log'
        $upgradeRemoved = Wait-Until -Condition { -not (Test-Path -LiteralPath $instUpgrade) } -TimeoutMs 15000
        $upgradeStillRoam = ((Get-TreeSnapshot (Join-Path $upgradeDataRoot 'Roaming\Runba')).digestText -eq $upgradeSnapshotRoam.digestText)
        $upgradeStillLocal = ((Get-TreeSnapshot (Join-Path $upgradeDataRoot 'Local\Runba')).digestText -eq $upgradeSnapshotLocal.digestText)
        Add-Check 'installer_version_upgrade_0_9_0_to_1_0_0_preserves_data' (
            ($upgradeInstall.exitCode -eq 0) -and $upgradeFiles.ok -and $upgradeRootReused -and $upgradeHashes -and $upgradeRoamOk -and $upgradeLocalOk -and
            ($upgradeLog -match 'existing uninstall log|append') -and ($upgradeUninstall.exitCode -eq 0) -and $upgradeRemoved -and $upgradeStillRoam -and $upgradeStillLocal
        ) ("090Install=$($prevInstall.exitCode) upgrade=$($upgradeInstall.exitCode) files=$($upgradeFiles.ok) rootReused=$upgradeRootReused hashes=$upgradeHashes dataRoam=$upgradeRoamOk dataLocal=$upgradeLocalOk appendLog=$($upgradeLog -match 'existing uninstall log|append') uninstall=$($upgradeUninstall.exitCode) removed=$upgradeRemoved preserveAfterUninstall=$($upgradeStillRoam -and $upgradeStillLocal)") ([ordered]@{
            logTail = Read-LogTail $upgradeInstall.log
            upgradeLogTail = Read-LogTail $upgradeUninstall.log
        })
    }
    catch {
        Add-Check 'installer_version_upgrade_0_9_0_to_1_0_0_preserves_data' $false ("版本覆盖升级验收失败：$($_.Exception.Message)")
    }

    # 升级中途失败故障回归：在全部载荷（含卸载器更新）替换后由测试专用缺失文件触发 Inno 回滚，
    # 断言旧版本二进制/卸载器/证明/用户数据原样保留，随后正常升级重试成功并保留数据。
    $instUpgradeFault = Join-Path $script:RunRoot 'inst-upgrade-fault'
    $faultDataRel = 'appdata-upgrade-fault'
    $faultDataRoot = Join-Path $script:RunRoot $faultDataRel
    try {
        if ($null -eq $prevSetup) { throw '旧版本测试安装包未生成，无法执行中途失败回归' }
        $faultPrevInstall = Invoke-InstallerTestMode -SetupExe $prevSetup -InstallDir $instUpgradeFault -LogName 'setup-fault-090.log' -TestDataRel $faultDataRel
        if ($faultPrevInstall.exitCode -ne 0) { throw "故障回归旧版本安装失败：$($faultPrevInstall.exitCode)" }
        $faultProof = Read-TestProof -InstallDir $instUpgradeFault -ExpectedDataRel $faultDataRel
        if (-not $faultProof.ok) { throw '故障回归旧版本证明未绑定专属隔离根' }
        $faultDataRoot = $faultProof.basePath
        $faultDataRoam = Join-Path $faultDataRoot 'Roaming\Runba\data'
        $faultDataLocal = Join-Path $faultDataRoot 'Local\Runba\logs'
        New-Item -ItemType Directory -Path $faultDataRoam, $faultDataLocal -Force | Out-Null
        Write-Utf8Text -Path (Join-Path $faultDataRoam 'fault-sentinel.txt') -Text "version=0.9.0`n"
        Write-Utf8Text -Path (Join-Path $faultDataLocal 'fault-sentinel.log') -Text "local=keep`n"
        $faultInstallSnapshot = Get-TreeSnapshot $instUpgradeFault
        $faultRoamSnapshot = Get-TreeSnapshot (Join-Path $faultDataRoot 'Roaming\Runba')
        $faultLocalSnapshot = Get-TreeSnapshot (Join-Path $faultDataRoot 'Local\Runba')
        $faultAttempt = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $instUpgradeFault -LogName 'setup-upgrade-fault.log' -TestDataRel $faultDataRel -ExtraArgs @('/TESTFAULT=mid-install')
        $faultLog = Read-InnoLog $faultAttempt.log
        $afterFaultInstall = Get-TreeSnapshot $instUpgradeFault
        $afterFaultRoam = Get-TreeSnapshot (Join-Path $faultDataRoot 'Roaming\Runba')
        $afterFaultLocal = Get-TreeSnapshot (Join-Path $faultDataRoot 'Local\Runba')
        $faultRolledBack = ($faultAttempt.exitCode -ne 0) -and ($faultLog -match 'Rolling back changes') -and
            ($afterFaultInstall.digestText -eq $faultInstallSnapshot.digestText) -and
            ($afterFaultRoam.digestText -eq $faultRoamSnapshot.digestText) -and ($afterFaultLocal.digestText -eq $faultLocalSnapshot.digestText)
        $faultRetry = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $instUpgradeFault -LogName 'setup-upgrade-fault-retry.log' -TestDataRel $faultDataRel
        $faultRetryHashes = $true
        foreach ($name in $expectedPayload) {
            $manifestBin = $manifest.binaries | Where-Object { $_.name -eq $name } | Select-Object -First 1
            if ((Get-Sha256Hex (Join-Path $instUpgradeFault $name)) -ne $manifestBin.sha256) { $faultRetryHashes = $false }
        }
        $faultRetryRoamOk = ((Get-TreeSnapshot (Join-Path $faultDataRoot 'Roaming\Runba')).digestText -eq $faultRoamSnapshot.digestText)
        $faultRetryLocalOk = ((Get-TreeSnapshot (Join-Path $faultDataRoot 'Local\Runba')).digestText -eq $faultLocalSnapshot.digestText)
        $faultUninstall = Invoke-UninstallerTestMode -InstallDir $instUpgradeFault -LogName 'uninstall-upgrade-fault.log'
        $faultRemoved = Wait-Until -Condition { -not (Test-Path -LiteralPath $instUpgradeFault) } -TimeoutMs 15000
        $faultDataStill = ((Get-TreeSnapshot (Join-Path $faultDataRoot 'Roaming\Runba')).digestText -eq $faultRoamSnapshot.digestText) -and
            ((Get-TreeSnapshot (Join-Path $faultDataRoot 'Local\Runba')).digestText -eq $faultLocalSnapshot.digestText)
        Add-Check 'installer_mid_upgrade_failure_rolls_back_and_retries' (
            $faultRolledBack -and ($faultRetry.exitCode -eq 0) -and $faultRetryHashes -and $faultRetryRoamOk -and $faultRetryLocalOk -and
            ($faultUninstall.exitCode -eq 0) -and $faultRemoved -and $faultDataStill
        ) ("faultExit=$($faultAttempt.exitCode) rollbackLog=$($faultLog -match 'Rolling back changes') installRestored=$($afterFaultInstall.digestText -eq $faultInstallSnapshot.digestText) dataRestored=$($afterFaultRoam.digestText -eq $faultRoamSnapshot.digestText) retryExit=$($faultRetry.exitCode) retryHashes=$faultRetryHashes dataKept=$faultDataStill uninstall=$($faultUninstall.exitCode) removed=$faultRemoved") ([ordered]@{
            faultLogTail = Read-LogTail $faultAttempt.log
            installSnapshotDigestCount = $faultInstallSnapshot.count
        })
    }
    catch {
        Add-Check 'installer_mid_upgrade_failure_rolls_back_and_retries' $false ("中途升级失败回滚验收失败：$($_.Exception.Message)")
    }

    # 异常恢复与防越界：目标冲突/祖先文件、非法测试目录、VCRUNTIME 前置提示与安全卸载证明负测。
    $conflictInstall = Join-Path $script:RunRoot 'inst-conflict'
    try {
        New-Item -ItemType Directory -Path (Join-Path $conflictInstall 'runba-script-worker.exe') -Force | Out-Null
        $conflictAttempt = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $conflictInstall -LogName 'setup-conflict.log' -TestDataRel 'appdata-conflict'
        $conflictClean = (-not (Test-Path -LiteralPath (Join-Path $conflictInstall 'runba.exe'))) -and
            (-not (Test-Path -LiteralPath (Join-Path $conflictInstall 'README.txt'))) -and
            (-not (Test-Path -LiteralPath (Join-Path $conflictInstall 'unins000.exe'))) -and
            (-not (Test-Path -LiteralPath (Join-Path $conflictInstall '.runba-install-mode')))
        Remove-Item -LiteralPath (Join-Path $conflictInstall 'runba-script-worker.exe') -Recurse -Force
        $conflictRetry = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $conflictInstall -LogName 'setup-conflict-retry.log' -TestDataRel 'appdata-conflict'
        $conflictFiles = Test-InstalledFileSet -InstallDir $conflictInstall -TestDataRel 'appdata-conflict'
        Add-Check 'installer_target_conflict_aborts_cleanly_and_recovers' (
            ($conflictAttempt.exitCode -ne 0) -and $conflictClean -and ($conflictRetry.exitCode -eq 0) -and $conflictFiles.ok
        ) "conflictExit=$($conflictAttempt.exitCode) noPartialFiles=$conflictClean retryExit=$($conflictRetry.exitCode) installed=$($conflictFiles.ok)"
        if ($conflictFiles.ok) {
            Invoke-UninstallerTestMode -InstallDir $conflictInstall -LogName 'uninstall-conflict-cleanup.log' | Out-Null
            Wait-Until -Condition { -not (Test-Path -LiteralPath $conflictInstall) } -TimeoutMs 15000 | Out-Null
        }
    }
    catch {
        Add-Check 'installer_target_conflict_aborts_cleanly_and_recovers' $false ("冲突恢复验收失败：$($_.Exception.Message)")
    }

    $blockerFile = Join-Path $script:RunRoot 'blocker-file'
    try {
        Write-Utf8Text -Path $blockerFile -Text "blocker`n"
        $blockedInstall = Join-Path $blockerFile 'child'
        $blockedAttempt = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $blockedInstall -LogName 'setup-blocked-ancestor.log' -TestDataRel 'appdata-blocked'
        $blockerStillFile = (Test-Path -LiteralPath $blockerFile -PathType Leaf) -and (-not (Test-Path -LiteralPath $blockedInstall))
        Add-Check 'installer_rejects_file_as_parent' (($blockedAttempt.exitCode -ne 0) -and $blockerStillFile) "exit=$($blockedAttempt.exitCode) blockerStillFile=$blockerStillFile childExists=$(Test-Path -LiteralPath $blockedInstall)"
    }
    catch {
        Add-Check 'installer_rejects_file_as_parent' $false ("祖先文件阻挡验收失败：$($_.Exception.Message)")
    }

    $unsafeTestsOk = $true
    $unsafeDetail = [System.Collections.Generic.List[string]]::new()
    try {
        $rootAsInstall = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $script:RunRoot -LogName 'setup-unsafe-root.log' -TestDataRel 'appdata-root'
        $rootRejected = ($rootAsInstall.exitCode -ne 0) -and (-not (Test-Path -LiteralPath (Join-Path $script:RunRoot 'unins000.exe')))
        $unsafeDetail.Add("rootExit=$($rootAsInstall.exitCode) rejected=$rootRejected")
        if (-not $rootRejected) { $unsafeTestsOk = $false }

        $outsideTemp = Join-Path ([System.IO.Path]::GetTempPath()) ('runba-p24w-outside-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
        $outsideInstall = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $outsideTemp -LogName 'setup-unsafe-outside.log' -TestDataRel 'appdata-outside'
        $outsideRejected = ($outsideInstall.exitCode -ne 0) -and (-not (Test-Path -LiteralPath $outsideTemp))
        $unsafeDetail.Add("outsideExit=$($outsideInstall.exitCode) rejected=$outsideRejected")
        if (-not $outsideRejected) { $unsafeTestsOk = $false; if (Test-Path -LiteralPath $outsideTemp) { Remove-Item -LiteralPath $outsideTemp -Recurse -Force -ErrorAction SilentlyContinue } }

        $badDataInstall = Join-Path $script:RunRoot 'inst-baddata'
        $badDataAttempt = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $badDataInstall -LogName 'setup-unsafe-testdata.log' -TestDataRel '..\evil'
        $badDataRejected = ($badDataAttempt.exitCode -ne 0) -and (-not (Test-Path -LiteralPath $badDataInstall))
        $unsafeDetail.Add("badTestDataExit=$($badDataAttempt.exitCode) rejected=$badDataRejected")
        if (-not $badDataRejected) { $unsafeTestsOk = $false }
    }
    catch {
        $unsafeTestsOk = $false
        $unsafeDetail.Add("异常：$($_.Exception.Message)")
    }
    Add-Check 'installer_rejects_unsafe_and_outside_temp_paths' $unsafeTestsOk ($unsafeDetail -join '；')

    # VCRUNTIME140 前置提示隔离负测：仅测试模式模拟缺失，必须失败且日志给出微软官方下载页面，不下载/不打包任何运行库。
    try {
        $vcrInstall = Join-Path $script:RunRoot 'inst-vcr'
        $vcrAttempt = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $vcrInstall -LogName 'setup-missing-vcruntime.log' -TestDataRel 'appdata-vcr' -ExtraArgs @('/SIMULATEMISSINGVCRUNTIME=1')
        $vcrLog = Read-InnoLog $vcrAttempt.log
        $vcrNoFiles = -not (Test-Path -LiteralPath $vcrInstall)
        $vcrMsgOk = ($vcrLog -match 'VCRUNTIME140\.dll') -and ($vcrLog -match 'https://learn\.microsoft\.com/cpp/windows/latest-supported-vc-redist')
        Add-Check 'installer_missing_vcruntime_official_hint' (($vcrAttempt.exitCode -ne 0) -and $vcrNoFiles -and $vcrMsgOk) (
            "exit=$($vcrAttempt.exitCode) noFiles=$vcrNoFiles officialHint=$vcrMsgOk") ([ordered]@{ logTail = Read-LogTail $vcrAttempt.log })
    }
    catch {
        Add-Check 'installer_missing_vcruntime_official_hint' $false ("VCRUNTIME 前置提示负测失败：$($_.Exception.Message)")
    }

    # 卸载证明失败关闭负测：标记缺失、损坏、TESTDATA 越界、MODE=INSTALLED 与 /TESTMODE 冲突、存在旧标记冲突，
    # 全部必须在测试模式卸载器初始化阶段拒绝且不删除任何安装/测试数据；恢复有效证明后才允许正常清理。
    $instProof = Join-Path $script:RunRoot 'inst-proof-negative'
    $proofDataRel = 'appdata-proof-negative'
    try {
        $proofInstall = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $instProof -LogName 'setup-proof-negative.log' -TestDataRel $proofDataRel
        if ($proofInstall.exitCode -ne 0) { throw "证明负测安装失败：$($proofInstall.exitCode)" }
        $proofInfo = Read-TestProof -InstallDir $instProof -ExpectedDataRel $proofDataRel
        if (-not $proofInfo.ok) { throw '证明负测安装未创建绑定隔离根' }
        $proofDataRoot = $proofInfo.basePath
        $proofRoamRunba = Join-Path $proofDataRoot 'Roaming\Runba'
        $proofLocalRunba = Join-Path $proofDataRoot 'Local\Runba'
        New-Item -ItemType Directory -Path (Join-Path $proofRoamRunba 'data'), (Join-Path $proofLocalRunba 'logs') -Force | Out-Null
        Write-Utf8Text -Path (Join-Path $proofRoamRunba 'data\proof-sentinel.txt') -Text "keep`n"
        Write-Utf8Text -Path (Join-Path $proofLocalRunba 'logs\proof-sentinel.log') -Text "keep`n"
        $proofRoamSnap = Get-TreeSnapshot $proofRoamRunba
        $proofLocalSnap = Get-TreeSnapshot $proofLocalRunba
        $markerPath = Join-Path $instProof '.runba-install-mode'
        $legacyPath = Join-Path $instProof '.runba-testmode'
        $identityPath = Join-Path $proofInfo.testRoot '.runba-isolation-id'
        $validMarker = [System.IO.File]::ReadAllText($markerPath, [System.Text.Encoding]::UTF8)
        $validIdentity = [System.IO.File]::ReadAllText($identityPath, [System.Text.Encoding]::UTF8)
        $validLines = @($validMarker -split "`r?`n" | Where-Object { $_ -ne '' })
        $realProof = [System.IO.File]::ReadAllText((Join-Path $PSScriptRoot 'files\install-mode-installed.txt'), [System.Text.Encoding]::UTF8)
        $proofCases = @(
            [ordered]@{ name = 'missing'; mutate = { param($c) Remove-Item -LiteralPath $c.marker -Force } },
            [ordered]@{ name = 'corrupt-proof'; mutate = { param($c) Write-Utf8Text -Path $c.marker -Text "RUNBA_MODE_PROOF=9`r`nMODE=TEST`r`nTESTDATA=$($c.dataRel)`r`n" } },
            [ordered]@{ name = 'old-v1-proof'; mutate = { param($c) Write-Utf8Text -Path $c.marker -Text "RUNBA_MODE_PROOF=1`r`nMODE=TEST`r`nTESTDATA=$($c.dataRel)`r`n" } },
            [ordered]@{ name = 'testdata-traversal'; mutate = { param($c) $new = @($c.lines); for ($i=0; $i -lt $new.Count; $i++) { if ($new[$i].StartsWith('TESTDATA=')) { $new[$i] = 'TESTDATA=..\outside' } }; Write-Utf8Text -Path $c.marker -Text (($new -join "`r`n") + "`r`n") } },
            [ordered]@{ name = 'root-tampered-fake-appdata'; mutate = { param($c) $new = @($c.lines); for ($i=0; $i -lt $new.Count; $i++) { if ($new[$i].StartsWith('TESTROOT=')) { $new[$i] = 'TESTROOT=' + (Join-Path $script:RunRoot 'fake-appdata') } }; Write-Utf8Text -Path $c.marker -Text (($new -join "`r`n") + "`r`n") } },
            [ordered]@{ name = 'identity-marker-missing'; mutate = { param($c) Remove-Item -LiteralPath $c.identity -Force } },
            [ordered]@{ name = 'conflict-installed-with-testflag'; mutate = { param($c) Write-Utf8Text -Path $c.marker -Text $c.realProof } },
            [ordered]@{ name = 'conflict-legacy-marker'; mutate = { param($c) Write-Utf8Text -Path $c.legacy -Text "TESTMODE=1`r`nTESTDATA=$($c.dataRel)`r`n" } }
        )
        $caseResults = [System.Collections.Generic.List[object]]::new()
        $allRefused = $true
        foreach ($case in $proofCases) {
            if (Test-Path -LiteralPath $legacyPath) { Remove-Item -LiteralPath $legacyPath -Force }
            Write-Utf8Text -Path $markerPath -Text $validMarker
            Write-Utf8Text -Path $identityPath -Text $validIdentity
            $context = [pscustomobject]@{ marker = $markerPath; legacy = $legacyPath; identity = $identityPath; dataRel = $proofDataRel; lines = $validLines; realProof = $realProof }
            & $case.mutate $context
            $attempt = Invoke-UninstallerTestMode -InstallDir $instProof -LogName ("uninstall-proof-" + $case.name + '.log') -ClearData
            $logText = Read-InnoLog $attempt.log
            $installIntact = (Test-Path -LiteralPath (Join-Path $instProof 'runba.exe') -PathType Leaf) -and (Test-Path -LiteralPath (Join-Path $instProof 'unins000.exe') -PathType Leaf)
            $dataIntact = ((Get-TreeSnapshot $proofRoamRunba).digestText -eq $proofRoamSnap.digestText) -and ((Get-TreeSnapshot $proofLocalRunba).digestText -eq $proofLocalSnap.digestText)
            $refused = ($attempt.exitCode -ne 0) -and $installIntact -and $dataIntact -and ($logText -match 'Uninstall aborted|Data cleanup refused')
            if (-not $refused) { $allRefused = $false }
            $caseResults.Add([ordered]@{ name = $case.name; exit = $attempt.exitCode; installIntact = $installIntact; dataIntact = $dataIntact; refusedLog = ($logText -match 'Uninstall aborted|Data cleanup refused') })
        }
        if (Test-Path -LiteralPath $legacyPath) { Remove-Item -LiteralPath $legacyPath -Force }
        Write-Utf8Text -Path $markerPath -Text $validMarker
        Write-Utf8Text -Path $identityPath -Text $validIdentity
        $validUninstall = Invoke-UninstallerTestMode -InstallDir $instProof -LogName 'uninstall-proof-valid.log' -ClearData
        $validRemoved = Wait-Until -Condition { -not (Test-Path -LiteralPath $instProof) } -TimeoutMs 15000
        $validDataGone = (-not (Test-Path -LiteralPath $proofRoamRunba)) -and (-not (Test-Path -LiteralPath $proofLocalRunba))
        Add-Check 'uninstaller_proof_fail_closed_missing_corrupt_conflict' ($allRefused -and ($validUninstall.exitCode -eq 0) -and $validRemoved -and $validDataGone) (
            "cases=$($caseResults.Count) allRefused=$allRefused validExit=$($validUninstall.exitCode) validRemoved=$validRemoved validDataRemoved=$validDataGone") ([ordered]@{ cases = $caseResults })
    }
    catch {
        Add-Check 'uninstaller_proof_fail_closed_missing_corrupt_conflict' $false ("卸载证明失败关闭负测异常：$($_.Exception.Message)")
    }

    # 路径重解析负测：绑定根数据目录树内目录联接与绑定根下 TESTDATA 基目录联接都必须阻断清理。
    try {
        $instReparse = Join-Path $script:RunRoot 'inst-reparse'
        $reparseDataRel = 'appdata-reparse'
        $reparseInstall = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $instReparse -LogName 'setup-reparse.log' -TestDataRel $reparseDataRel
        if ($reparseInstall.exitCode -ne 0) { throw "重解析负测安装失败：$($reparseInstall.exitCode)" }
        $reparseProof = Read-TestProof -InstallDir $instReparse -ExpectedDataRel $reparseDataRel
        if (-not $reparseProof.ok) { throw '重解析负测安装证明未绑定隔离根' }
        $reparseDataRoot = $reparseProof.basePath
        $reparseRoamRunba = Join-Path $reparseDataRoot 'Roaming\Runba'
        $reparseLocalRunba = Join-Path $reparseDataRoot 'Local\Runba'
        New-Item -ItemType Directory -Path (Join-Path $reparseRoamRunba 'data'), (Join-Path $reparseLocalRunba 'logs') -Force | Out-Null
        Write-Utf8Text -Path (Join-Path $reparseRoamRunba 'data\real-sentinel.txt') -Text "real`n"
        Write-Utf8Text -Path (Join-Path $reparseLocalRunba 'logs\local-sentinel.log') -Text "local`n"
        $outsideTarget = Join-Path $script:RunRoot 'reparse-outside-target'
        New-Item -ItemType Directory -Path $outsideTarget -Force | Out-Null
        Write-Utf8Text -Path (Join-Path $outsideTarget 'outside-sentinel.txt') -Text "outside`n"
        $junctionChild = Join-Path $reparseRoamRunba 'data\junction-out'
        New-Item -ItemType Junction -Path $junctionChild -Target $outsideTarget | Out-Null
        $reparseUninstall = Invoke-UninstallerTestMode -InstallDir $instReparse -LogName 'uninstall-reparse.log' -ClearData
        $reparseRemoved = Wait-Until -Condition { -not (Test-Path -LiteralPath $instReparse) } -TimeoutMs 15000
        $reparseLog = Read-InnoLog $reparseUninstall.log
        $reparseDataKept = (Test-Path -LiteralPath (Join-Path $reparseRoamRunba 'data\real-sentinel.txt') -PathType Leaf) -and
            (Test-Path -LiteralPath (Join-Path $reparseLocalRunba 'logs\local-sentinel.log') -PathType Leaf) -and
            (Test-Path -LiteralPath (Join-Path $outsideTarget 'outside-sentinel.txt') -PathType Leaf)
        [System.IO.Directory]::Delete($junctionChild)

        $instReparseBase = Join-Path $script:RunRoot 'inst-reparse-base'
        $baseLinkName = 'reparse-base-link'
        $baseInstall = Invoke-InstallerTestMode -SetupExe $setupPath -InstallDir $instReparseBase -LogName 'setup-reparse-base.log' -TestDataRel $baseLinkName
        if ($baseInstall.exitCode -ne 0) { throw "基目录重解析负测安装失败：$($baseInstall.exitCode)" }
        $baseProof = Read-TestProof -InstallDir $instReparseBase -ExpectedDataRel $baseLinkName
        if (-not $baseProof.ok) { throw '基目录重解析负测证明未绑定隔离根' }
        $baseTarget = Join-Path $script:RunRoot 'reparse-base-target'
        New-Item -ItemType Directory -Path (Join-Path $baseTarget 'Roaming\Runba\data') -Force | Out-Null
        Write-Utf8Text -Path (Join-Path $baseTarget 'Roaming\Runba\data\base-sentinel.txt') -Text "base`n"
        $baseJunction = $baseProof.basePath
        New-Item -ItemType Junction -Path $baseJunction -Target $baseTarget | Out-Null
        $baseUninstall = Invoke-UninstallerTestMode -InstallDir $instReparseBase -LogName 'uninstall-reparse-base.log' -ClearData
        $baseRemoved = Wait-Until -Condition { -not (Test-Path -LiteralPath $instReparseBase) } -TimeoutMs 15000
        $baseLog = Read-InnoLog $baseUninstall.log
        $baseDataKept = Test-Path -LiteralPath (Join-Path $baseTarget 'Roaming\Runba\data\base-sentinel.txt') -PathType Leaf
        [System.IO.Directory]::Delete($baseJunction)
        $reparseBlocked = ($reparseUninstall.exitCode -eq 0) -and $reparseRemoved -and $reparseDataKept -and ($reparseLog -match 'Data cleanup refused') -and
            ($baseUninstall.exitCode -eq 0) -and $baseRemoved -and $baseDataKept -and ($baseLog -match 'Data cleanup refused')
        Add-Check 'uninstaller_blocks_reparse_points_in_data_cleanup' $reparseBlocked (
            "childExit=$($reparseUninstall.exitCode) childRemoved=$reparseRemoved childDataKept=$reparseDataKept refusedLog=$($reparseLog -match 'Data cleanup refused') baseExit=$($baseUninstall.exitCode) baseRemoved=$baseRemoved baseDataKept=$baseDataKept baseRefusedLog=$($baseLog -match 'Data cleanup refused')")
    }
    catch {
        Add-Check 'uninstaller_blocks_reparse_points_in_data_cleanup' $false ("路径重解析阻断验收失败：$($_.Exception.Message)")
    }

    # 汇总性检查：系统注册表键在测试前后均未出现；测试模式日志未触发快捷方式/注册表创建。
    $systemAfter = [ordered]@{
        uninstallKeyExists = Test-Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1'
        softwareKeyExists = Test-Path 'HKCU:\Software\Runba'
    }
    $registryOk = (-not $script:SystemBefore.uninstallKeyExists) -and (-not $script:SystemBefore.softwareKeyExists) -and
        (-not $systemAfter.uninstallKeyExists) -and (-not $systemAfter.softwareKeyExists)
    Add-Check 'test_mode_leaves_registry_untouched' $registryOk (
        "before(uninstall=$($script:SystemBefore.uninstallKeyExists),software=$($script:SystemBefore.softwareKeyExists)) after(uninstall=$($systemAfter.uninstallKeyExists),software=$($systemAfter.softwareKeyExists))") ([ordered]@{
            before = $script:SystemBefore
            after = $systemAfter
        })

    $exitCode = 0
    if (($script:Pending.Count -gt 0) -and (-not $script:AllowPendingPortableRuntime)) { $exitCode = 2 }
}
catch {
    Add-Check 'verification_aborted' $false ("验收流程异常终止：$($_.Exception.Message)")
    $exitCode = 1
}
finally {
    # 清理：终止本次自有 Job、关闭私有桌面、恢复当前桌面检查，再清理独立临时根。
    $cleanupErrors = [System.Collections.Generic.List[string]]::new()
    try {
        foreach ($hostProc in $script:Hosts) {
            try {
                if ($hostProc.HostAlive()) {
                    $hostProc.TerminateJob() | Out-Null
                    $hostProc.WaitForExit(5000) | Out-Null
                }
                $pids = @($hostProc.QueryJobPids())
                if ($pids.Count -gt 0) { $cleanupErrors.Add("Job 残留 PID：$($pids -join ',')") }
                $closed = $hostProc.CloseResources()
                if (-not $closed.AllClosed) { $cleanupErrors.Add('自有进程句柄关闭失败') }
            }
            catch { $cleanupErrors.Add("进程清理异常：$($_.Exception.Message)") }
        }
        if ($null -ne $script:Desktop) {
            $closedDesktop = $script:Desktop.Close()
            if (-not $closedDesktop) { $cleanupErrors.Add('私有桌面关闭失败') }
            $script:Desktop = $null
        }
        $script:CurrentDesktopAfter = [RunbaP24.Native]::GetCurrentDesktopName()
        if ($script:CurrentDesktopAfter -ne $script:CurrentDesktopBefore) {
            $cleanupErrors.Add("当前桌面发生变化：$($script:CurrentDesktopBefore) -> $($script:CurrentDesktopAfter)")
        }
        if ($script:RunRoot -and (Test-Path -LiteralPath $script:RunRoot)) {
            if ($KeepTemp) {
                Write-Step "保留临时验收目录：$($script:RunRoot)"
            }
            else {
                for ($attempt = 0; $attempt -lt 5; $attempt++) {
                    try {
                        Remove-Item -LiteralPath $script:RunRoot -Recurse -Force -ErrorAction Stop
                        break
                    }
                    catch {
                        Start-Sleep -Milliseconds 300
                    }
                }
                if (Test-Path -LiteralPath $script:RunRoot) {
                    $cleanupErrors.Add("临时验收目录未删除：$($script:RunRoot)")
                }
            }
        }
    }
    catch {
        $cleanupErrors.Add("清理阶段异常：$($_.Exception.Message)")
    }
    $script:Cleanup = [ordered]@{
        tempRoot = $script:RunRoot
        tempKept = [bool]$KeepTemp
        tempRemoved = if ($script:RunRoot) { -not (Test-Path -LiteralPath $script:RunRoot) } else { $true }
        privateDesktopClosed = ($null -eq $script:Desktop)
        currentDesktopBefore = $script:CurrentDesktopBefore
        currentDesktopAfter = $script:CurrentDesktopAfter
        desktopUnchanged = ($script:CurrentDesktopBefore -eq $script:CurrentDesktopAfter)
        windowStation = $script:WindowStation
        residualJobProcesses = @($script:Hosts | ForEach-Object { try { @($_.QueryJobPids()) } catch { @() } } | Where-Object { $_ })
        errors = @($cleanupErrors)
    }
    $cleanupPass = ($cleanupErrors.Count -eq 0) -and $script:Cleanup.desktopUnchanged -and $script:Cleanup.privateDesktopClosed -and
        ($KeepTemp -or $script:Cleanup.tempRemoved)
    Add-Check 'cleanup_no_residue_or_desktop_switch' $cleanupPass (
        "desktopUnchanged=$($script:Cleanup.desktopUnchanged) desktopClosed=$($script:Cleanup.privateDesktopClosed) tempRemoved=$($script:Cleanup.tempRemoved) kept=$($script:Cleanup.tempKept) errors=$($cleanupErrors.Count)") $script:Cleanup

    $failedChecks = @($script:Checks | Where-Object { -not $_.pass })
    if ($failedChecks.Count -gt 0) {
        $exitCode = 1
    }
    elseif ($script:Pending.Count -gt 0) {
        $exitCode = if ($script:AllowPendingPortableRuntime) { 0 } else { 2 }
    }
    $verdict = if ($failedChecks.Count -gt 0) { 'fail' } elseif ($script:Pending.Count -gt 0) { if ($script:AllowPendingPortableRuntime) { 'pass_with_pending' } else { 'pending' } } else { 'pass' }
    if ($script:Paths) {
        $reportObject = [ordered]@{
            schemaVersion = 1
            task = 'P24w2'
            product = 'Runba'
            version = $Version
            arch = $Arch
            startedAtUtc = $script:StartedUtc
            finishedAtUtc = [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')
            environment = [ordered]@{
                os = 'windows'
                osVersion = [System.Environment]::OSVersion.VersionString
                pwsh = $PSVersionTable.PSVersion.ToString()
                script = $PSCommandPath
                scriptSha256 = Get-Sha256Hex $PSCommandPath
                artifactsDir = $script:Paths.artifacts
                binDir = $script:Paths.bin
            }
            artifacts = [ordered]@{
                setup = $setupName
                setupSha256 = $setupSha
                setupSize = if ($setupPath) { (Get-Item -LiteralPath $setupPath).Length } else { 0 }
                portableZip = $zipName
                portableZipSha256 = $zipSha
                portableZipSize = if ($zipPath) { (Get-Item -LiteralPath $zipPath).Length } else { 0 }
                manifest = $manifestName
                manifestSha256 = if ($manifestPath -and (Test-Path -LiteralPath $manifestPath)) { Get-Sha256Hex $manifestPath } else { $null }
                setupAuthenticodeStatus = $setupSig
                signingPerformed = $signingPerformed
            }
            summary = [ordered]@{
                total = $script:Checks.Count
                passed = $script:Checks.Count - $failedChecks.Count
                failed = $failedChecks.Count
                failedIds = @($failedChecks | ForEach-Object { $_.id })
                pending = $script:Pending.Count
                pendingIds = @($script:Pending | ForEach-Object { $_.id })
                verdict = $verdict
            }
            pending = @($script:Pending)
            checks = @($script:Checks)
            cleanup = $script:Cleanup
        }
        try {
            Write-JsonFile -Path $script:Paths.report -Value $reportObject
            Write-Step "报告：$($script:Paths.report)"
        }
        catch {
            Write-Host "写入验收报告失败：$($_.Exception.Message)" -ForegroundColor Red
            $exitCode = 1
        }
    }
    Write-Host ("[summary] total={0} passed={1} failed={2} pending={3} verdict={4}" -f $script:Checks.Count, ($script:Checks.Count - $failedChecks.Count), $failedChecks.Count, $script:Pending.Count, $verdict)
}

exit $exitCode
