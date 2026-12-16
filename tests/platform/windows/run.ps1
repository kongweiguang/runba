# @author kongweiguang
#requires -Version 7.0
<#
P23w Windows 验收脚本（PowerShell 7）。
只使用预构建的 Release runba.exe 与同目录 runba-script-worker.exe，不运行 Cargo/npm，
不读取或写入 target/soak，不接触用户当前桌面、真实剪贴板、正式数据或系统配置。

行为验证全部在 CreateDesktopW 建立的私有桌面与每进程独立 Job Object 内进行：
隐藏启动、状态与隔离目录、二次实例转发、toggle 显隐、真实 RegisterHotKey 冲突、
事务式改键失败保留旧键、冲突恢复、有序退出清理、优雅/异常退出后的同 profile 重启，
并只读核对 P10/P17/P21 与原始六包证据的摘要和通过状态。
#>

param(
    [string]$RepoRoot = '',
    [string]$RunbaBin = '',
    [string]$WorkerBin = '',
    [string]$Report = '',
    [switch]$KeepTemp
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# 内嵌 Win32 辅助类：只做私有桌面、Job、自有进程句柄和私有桌面窗口枚举，
# 不调用 SwitchDesktop/SetThreadDesktop、不注入输入、不访问剪贴板或系统进程表。
$script:NativeSource = @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace RunbaP23
{
    /// <summary>
    /// 集中承载本验收需要的 Win32 P/Invoke 声明，便于审计所有系统调用边界。
    /// </summary>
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

        [StructLayout(LayoutKind.Sequential)]
        internal struct RECT
        {
            public int Left;
            public int Top;
            public int Right;
            public int Bottom;
        }

        internal delegate bool ConsoleCtrlDelegate(uint ctrlType);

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

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool SetConsoleCtrlHandler(ConsoleCtrlDelegate handler, bool add);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool EnumDesktopWindows(IntPtr hDesktop, EnumWindowsProc lpfn, IntPtr lParam);

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool IsWindowVisible(IntPtr hWnd);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);

        [DllImport("user32.dll")]
        internal static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

        internal delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
    }

    /// <summary>私有桌面窗口的物理矩形与归属 PID；只枚举本脚本创建的桌面句柄。</summary>
    public sealed class WindowInfo
    {
        public long Hwnd;
        public uint Pid;
        public int X;
        public int Y;
        public int Width;
        public int Height;
    }

    /// <summary>有界等待自有进程退出的结果，区分超时与真实退出码。</summary>
    public sealed class ExitResult
    {
        public bool Exited;
        public uint ExitCode;
    }

    /// <summary>关闭自有进程句柄与 Job 句柄的结果，逐项记录便于报告定位清理失败。</summary>
    public sealed class CloseResult
    {
        public bool ProcessHandleClosed;
        public bool JobHandleClosed;
        public bool AllClosed;
    }

    /// <summary>
    /// 私有桌面句柄包装：只保存本次 CreateDesktopW 的桌面，不切换当前线程桌面；
    /// 窗口枚举只在本桌面句柄上执行，避免看到用户桌面窗口。
    /// </summary>
    public sealed class PrivateDesktop
    {
        private static readonly NativeMethods.EnumWindowsProc s_enumCallback = OnEnumWindow;
        private static List<WindowInfo> s_enumResults = new List<WindowInfo>();
        private static uint s_enumPid;
        private IntPtr _handle;
        private string _name;
        private bool _closed;

        internal PrivateDesktop(IntPtr handle, string name)
        {
            _handle = handle;
            _name = name;
        }

        /// <summary>本次私有桌面的内核句柄，只用于本桌面窗口枚举与最终关闭。</summary>
        public IntPtr Handle { get { return _handle; } }

        /// <summary>私有桌面名称，用于 CreateProcessW 的 lpDesktop 与证据记录。</summary>
        public string Name { get { return _name; } }

        /// <summary>读取本私有桌面内指定 PID 的可见顶层窗口矩形，不触碰其他桌面。</summary>
        public WindowInfo[] GetVisibleWindows(uint filterPid)
        {
            if (_closed || _handle == IntPtr.Zero) return new WindowInfo[0];
            s_enumPid = filterPid;
            s_enumResults = new List<WindowInfo>();
            NativeMethods.EnumDesktopWindows(_handle, s_enumCallback, IntPtr.Zero);
            return s_enumResults.ToArray();
        }

        /// <summary>EnumDesktopWindows 回调：仅收集可见且 PID 匹配的窗口，避免采集无关界面。</summary>
        private static bool OnEnumWindow(IntPtr hWnd, IntPtr lParam)
        {
            if (!NativeMethods.IsWindowVisible(hWnd)) return true;
            uint pid;
            NativeMethods.GetWindowThreadProcessId(hWnd, out pid);
            if (s_enumPid != 0 && pid != s_enumPid) return true;
            NativeMethods.RECT rect;
            if (!NativeMethods.GetWindowRect(hWnd, out rect)) return true;
            WindowInfo info = new WindowInfo();
            info.Hwnd = hWnd.ToInt64();
            info.Pid = pid;
            info.X = rect.Left;
            info.Y = rect.Top;
            info.Width = rect.Right - rect.Left;
            info.Height = rect.Bottom - rect.Top;
            s_enumResults.Add(info);
            return true;
        }

        /// <summary>关闭私有桌面句柄；幂等且如实返回 Win32 结果。</summary>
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

    /// <summary>
    /// 本脚本创建的单个宿主/客户端进程包装：拥有独立 Job Object 与进程句柄，
    /// 只查询自己的 Job 进程列表，不枚举或终止系统其他进程。
    /// </summary>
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

        /// <summary>只通过自己的进程句柄判断存活，避免触碰其他实例或系统进程。</summary>
        public bool HostAlive()
        {
            if (_closed || _process == IntPtr.Zero) return false;
            return NativeMethods.WaitForSingleObject(_process, 0) == NativeMethods.WAIT_TIMEOUT;
        }

        /// <summary>有界等待自己的进程退出；超时不抛出，由脚本决定终止或报错。</summary>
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

        /// <summary>读取本 Job 当前活动 PID 列表，用于退出后确认没有遗留子进程。</summary>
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
                        throw new Exception("QueryInformationJobObject(进程列表) 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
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
            throw new Exception("Job 活动进程数量超过本次查询上限");
        }

        /// <summary>只终止本进程所属 Job 的兜底路径，返回 Win32 是否成功。</summary>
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

    /// <summary>无状态 Win32 入口与私有桌面/进程创建方法，所有资源由调用方显式关闭。</summary>
    public static class Native
    {
        private static volatile bool s_interruptRequested;
        private static readonly NativeMethods.ConsoleCtrlDelegate s_ctrlHandler = OnConsoleCtrl;
        private static bool s_handlerInstalled;

        /// <summary>拦截 Ctrl+C/Ctrl+Break 以执行安全清理并写出失败报告，不触碰窗口关闭事件。</summary>
        public static void InstallInterruptHandler()
        {
            if (s_handlerInstalled) return;
            if (!NativeMethods.SetConsoleCtrlHandler(s_ctrlHandler, true))
            {
                int error = Marshal.GetLastWin32Error();
                throw new Exception("SetConsoleCtrlHandler 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
            }
            s_handlerInstalled = true;
        }

        /// <summary>控制台中断回调只置位，由脚本在安全检查点完成清理并写出失败报告。</summary>
        private static bool OnConsoleCtrl(uint ctrlType)
        {
            if (ctrlType == 0 || ctrlType == 1)
            {
                s_interruptRequested = true;
                return true;
            }
            return false;
        }

        public static bool InterruptRequested { get { return s_interruptRequested; } }

        /// <summary>读取当前线程桌面名称，用于前后对比证明未切换用户桌面。</summary>
        public static string GetCurrentDesktopName()
        {
            IntPtr desktop = NativeMethods.GetThreadDesktop(NativeMethods.GetCurrentThreadId());
            return GetUserObjectName(desktop, "当前线程桌面");
        }

        /// <summary>读取当前窗口站名称，仅作为环境证据。</summary>
        public static string GetCurrentWindowStationName()
        {
            IntPtr station = NativeMethods.GetProcessWindowStation();
            return GetUserObjectName(station, "当前窗口站");
        }

        /// <summary>读取 USEROBJECT 名称的统一实现，失败时抛出具体 Win32 原因。</summary>
        private static string GetUserObjectName(IntPtr handle, string label)
        {
            if (handle == IntPtr.Zero) throw new Exception("无法获取" + label + "句柄");
            uint needed = 0;
            NativeMethods.GetUserObjectInformationW(handle, NativeMethods.UOI_NAME, IntPtr.Zero, 0, out needed);
            if (needed == 0)
            {
                int error = Marshal.GetLastWin32Error();
                throw new Exception("查询" + label + "名称长度失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
            }
            IntPtr buffer = Marshal.AllocHGlobal((int)needed);
            try
            {
                uint written = 0;
                if (!NativeMethods.GetUserObjectInformationW(handle, NativeMethods.UOI_NAME, buffer, needed, out written))
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("读取" + label + "名称失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
                }
                return Marshal.PtrToStringUni(buffer) ?? "";
            }
            finally
            {
                Marshal.FreeHGlobal(buffer);
            }
        }

        /// <summary>创建唯一私有桌面并核对内核对象名称，绝不调用 SwitchDesktop。</summary>
        public static PrivateDesktop CreatePrivateDesktop(string desktopName)
        {
            IntPtr desktop = NativeMethods.CreateDesktopW(
                desktopName, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero);
            if (desktop == IntPtr.Zero)
            {
                int error = Marshal.GetLastWin32Error();
                throw new Exception("CreateDesktopW 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
            }
            string actualName = GetUserObjectName(desktop, "私有桌面");
            if (actualName != desktopName)
            {
                NativeMethods.CloseDesktop(desktop);
                throw new Exception("私有桌面名称不一致：期望 " + desktopName + "，实际 " + actualName);
            }
            return new PrivateDesktop(desktop, desktopName);
        }

        /// <summary>按 Windows 命令行规则引用单个参数，直接调用 CreateProcessW 不经过 shell。</summary>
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
        /// 在指定私有桌面创建宿主进程：先挂起创建，加入独立 Job 后再恢复，
        /// 保证后续子进程从创建起点就在可控 Job 内；输出重定向到独立日志文件。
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
                    throw new Exception("CreateJobObjectW 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
                }
                NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION limit =
                    new NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION();
                limit.BasicLimitInformation.LimitFlags = NativeMethods.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if (!NativeMethods.SetInformationJobObject(
                    job, NativeMethods.JobObjectExtendedLimitInformation, ref limit,
                    (uint)Marshal.SizeOf(typeof(NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION))))
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("SetInformationJobObject 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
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
                    throw new Exception("创建重定向文件句柄失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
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
                    throw new Exception("CreateProcessW 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
                }
                process = info.hProcess;
                thread = info.hThread;
                if (!NativeMethods.AssignProcessToJobObject(job, process))
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("AssignProcessToJobObject 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
                }
                uint resumed = NativeMethods.ResumeThread(thread);
                if (resumed == 0xFFFFFFFF)
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("ResumeThread 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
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
}
'@

try {
    if (-not ('RunbaP23.Native' -as [type])) {
        Add-Type -TypeDefinition $script:NativeSource -Language CSharp -ErrorAction Stop
    }
    [RunbaP23.Native]::InstallInterruptHandler()
} catch {
    Write-Host "P23w 初始化 Win32 辅助类失败：$($_.Exception.Message)" -ForegroundColor Red
    exit 2
}

$script:Invariant = [System.Globalization.CultureInfo]::InvariantCulture
$script:Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$script:Checks = [System.Collections.Generic.List[object]]::new()
$script:Hosts = [System.Collections.Generic.List[object]]::new()
$script:Anomalies = [System.Collections.Generic.List[string]]::new()
$script:Events = $null
$script:RunDir = $null
$script:ReportPath = $null
$script:PinnedRunba = $null
$script:PinnedWorker = $null
$script:RumbaInfo = $null
$script:WorkerInfo = $null
$script:GuardStatus = $null
$script:Desktop = $null
$script:DesktopBefore = ''
$script:DesktopName = ''
$script:IsolatedRootA = ''
$script:IsolatedRootB = ''
$script:IsolatedRootGuard = ''
$script:ProfileA = ''
$script:ProfileB = ''
$script:ProfileGuard = ''
$script:ShortcutA = 'Ctrl+Alt+Shift+F11'
$script:ShortcutGuard = 'Alt+Space'
$script:ShortcutAlt = 'Ctrl+Alt+Shift+F9'
$script:LastWaitProblem = ''
$script:StartedUtc = ''
$script:Environment = $null
$script:ReusedEvidence = $null
$script:FinalCleanup = $null
$script:RunDirRemoved = $false
$pluginHostInfo = $null
$p22RunbaHash = 'b855c731685d54e26145c34e65a79d332120ae56362a14b54f17f1e257cde523'
$p22WorkerHash = 'b1a5fba504ab558e1d6c6471b4e0657c7026a1ab16e79a670b3d0e808244251b'

# 计算单调秒数，避免系统时钟调整影响超时判断与耗时证据。
function Get-MonotonicSeconds {
    return [double][System.Diagnostics.Stopwatch]::GetTimestamp() / [double][System.Diagnostics.Stopwatch]::Frequency
}

# 按 UTC ISO-8601 毫秒输出时间，报告可跨时区复核且不依赖本地区域格式。
function Get-UtcNowText {
    return [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ', $script:Invariant)
}

# 写 UTF-8 无 BOM 文件，避免 Windows PowerShell 默认编码污染机器可读报告。
function Write-Utf8Text([string]$Path, [string]$Text) {
    [System.IO.File]::WriteAllText($Path, $Text, $script:Utf8NoBom)
}

# 以固定缩进序列化 JSON 报告，统一深度避免嵌套结构被截断。
function Write-JsonFile([string]$Path, [object]$Value) {
    $json = $Value | ConvertTo-Json -Depth 24
    Write-Utf8Text -Path $Path -Text ($json + [Environment]::NewLine)
}

# 追加生命周期事件到 NDJSON 并立即 flush，便于异常中断时保留已执行步骤。
function Write-Event([string]$Kind, [hashtable]$Data = @{}) {
    if ($null -eq $script:Events) { return }
    $record = [ordered]@{ utc = Get-UtcNowText; kind = $Kind }
    foreach ($key in $Data.Keys) { $record[$key] = $Data[$key] }
    $script:Events.WriteLine(($record | ConvertTo-Json -Compress -Depth 12))
    $script:Events.Flush()
}

# 计算文件 SHA-256，统一小写十六进制作为固定副本与复用证据的核对格式。
function Get-Sha256Hex([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 读取文本文件尾部，使用共享只读句柄以兼容宿主仍在写入的日志。
function Read-LogTail([string]$Path, [int]$MaxChars = 4000) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return '' }
    try {
        $stream = [System.IO.FileStream]::new(
            $Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read,
            [System.IO.FileShare]::ReadWrite, 4096, [System.IO.FileOptions]::SequentialScan)
        try {
            $reader = [System.IO.StreamReader]::new($stream, [System.Text.Encoding]::UTF8, $true)
            $text = $reader.ReadToEnd()
            if ($text.Length -gt $MaxChars) { return $text.Substring($text.Length - $MaxChars) }
            return $text
        } finally {
            $stream.Dispose()
        }
    } catch {
        return "<无法读取日志：$($_.Exception.Message)>"
    }
}

# 定位主仓根目录：显式参数优先，否则从脚本向上查找含 Cargo.toml 与桌面 crate 的目录。
function Resolve-RepoRoot([string]$Explicit) {
    if ($Explicit -ne '') {
        $resolved = (Resolve-Path -LiteralPath $Explicit).Path
        if (-not (Test-Path (Join-Path $resolved 'crates\desktop\Cargo.toml'))) {
            throw "指定的主仓缺少 crates/desktop/Cargo.toml：$resolved"
        }
        return $resolved
    }
    $cursor = $PSScriptRoot
    for ($i = 0; $i -lt 8; $i += 1) {
        if ((Test-Path (Join-Path $cursor 'crates\desktop\Cargo.toml')) -and
            (Test-Path (Join-Path $cursor 'Cargo.toml'))) {
            return (Resolve-Path -LiteralPath $cursor).Path
        }
        $parent = Split-Path -Parent $cursor
        if ($parent -eq $cursor) { break }
        $cursor = $parent
    }
    throw '无法定位主仓根目录：请通过 -RepoRoot 指定'
}

# 在验收开始前确认指定构建产物存在，缺失时提示由主控预先准备而非触发重编。
function Require-Binary([string]$Path, [string]$Label) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "缺少$Label：$Path（本验收不重编宿主，请先准备预构建产物）"
    }
    return (Resolve-Path -LiteralPath $Path).Path
}

# 复制预构建二进制到唯一运行目录并核对复制前后哈希，避免并行构建影响本次证据。
function Copy-PinnedBinary([string]$Source, [string]$Destination, [string]$Label) {
    $sourceHash = Get-Sha256Hex $Source
    Copy-Item -LiteralPath $Source -Destination $Destination -Force
    $pinnedHash = Get-Sha256Hex $Destination
    if ($pinnedHash -ne $sourceHash) {
        throw "$Label 固定副本哈希与源不一致：$Source -> $Destination"
    }
    $item = Get-Item -LiteralPath $Source
    return [ordered]@{
        label = $Label
        sourcePath = $Source
        sourceSha256 = $sourceHash
        sourceLength = $item.Length
        sourceLastWriteUtc = $item.LastWriteTimeUtc.ToString('yyyy-MM-ddTHH:mm:ss.fffZ', $script:Invariant)
        pinnedPath = $Destination
        pinnedSha256Before = $pinnedHash
        pinnedSha256After = $null
        pinnedHashUnchanged = $false
    }
}

# 记录单项验收结论并同步打印；失败不抛出，便于收集多项缺口后统一写报告。
function Add-Check([string]$Name, [bool]$Pass, [string]$Detail) {
    $entry = [ordered]@{ name = $Name; pass = $Pass; detail = $Detail }
    $script:Checks.Add($entry)
    $mark = if ($Pass) { 'PASS' } else { 'FAIL' }
    Write-Host "P23w [$mark] $Name：$Detail"
    Write-Event -Kind 'check' -Data @{ name = $Name; pass = $Pass; detail = $Detail }
}

# 以无窗口同步短进程调用 CLI 客户端命令；只用于状态/控制命令，不创建后台助手。
function Invoke-RunbaClient([string]$Exe, [string[]]$Arguments, [int]$TimeoutMs, [string]$WorkingDirectory) {
    $started = Get-MonotonicSeconds
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $Exe
    $psi.WorkingDirectory = $WorkingDirectory
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    foreach ($arg in $Arguments) { $psi.ArgumentList.Add($arg) }
    $proc = [System.Diagnostics.Process]::new()
    $proc.StartInfo = $psi
    try {
        [void]$proc.Start()
        $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
        $stderrTask = $proc.StandardError.ReadToEndAsync()
        $timedOut = -not $proc.WaitForExit($TimeoutMs)
        if ($timedOut) {
            try { $proc.Kill($true) } catch { }
            [void]$proc.WaitForExit(3000)
        }
        $stdout = $stdoutTask.GetAwaiter().GetResult()
        $stderr = $stderrTask.GetAwaiter().GetResult()
        $elapsedMs = ((Get-MonotonicSeconds) - $started) * 1000.0
        return [ordered]@{
            timedOut = $timedOut
            exitCode = if ($timedOut) { $null } else { $proc.ExitCode }
            stdout = $stdout
            stderr = $stderr
            elapsedMs = [Math]::Round($elapsedMs, 3)
        }
    } finally {
        $proc.Dispose()
    }
}

# 执行 status 并解析 JSON，同时保留原始退出码/错误文本供失败分支记录。
function Invoke-StatusRequest([string]$Profile, [int]$TimeoutMs = 10000) {
    $res = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('status', '--profile', $Profile) -TimeoutMs $TimeoutMs -WorkingDirectory $script:RunDir
    $status = $null
    $parseError = ''
    if (-not $res.timedOut -and $res.exitCode -eq 0) {
        try {
            $status = $res.stdout | ConvertFrom-Json -Depth 20
        } catch {
            $parseError = $_.Exception.Message
        }
    }
    return [pscustomobject]@{ result = $res; status = $status; parseError = $parseError }
}

# 轮询 status 直到满足条件且 PID/profile 匹配本次启动的宿主，避免连到其他实例。
function Wait-HostStatus([object]$HostInfo, [scriptblock]$Predicate, [int]$TimeoutSeconds) {
    $deadline = (Get-MonotonicSeconds) + $TimeoutSeconds
    $script:LastWaitProblem = ''
    while ((Get-MonotonicSeconds) -lt $deadline) {
        if ([RunbaP23.Native]::InterruptRequested) {
            $script:LastWaitProblem = '收到控制台中断'
            return $null
        }
        if (-not $HostInfo.Process.HostAlive()) {
            $exit = $HostInfo.Process.WaitForExit(0)
            $script:LastWaitProblem = "宿主已提前退出，exitCode=$($exit.ExitCode)"
            return $null
        }
        $probe = Invoke-StatusRequest -Profile $HostInfo.Profile
        if ($null -ne $probe.status) {
            $s = $probe.status
            if (($s.running -eq $true) -and ([uint32]$s.pid -eq [uint32]$HostInfo.Process.HostPid) -and ($s.profile -eq $HostInfo.Profile)) {
                if (& $Predicate $s) { return $s }
                $script:LastWaitProblem = "status 条件尚未满足：visible=$($s.visible)，shortcut=$($s.shortcut.state)/$($s.shortcut.active)"
            } else {
                $script:LastWaitProblem = "status 字段不匹配：running=$($s.running) pid=$($s.pid) profile=$($s.profile)"
            }
        } elseif ($probe.result.timedOut) {
            $script:LastWaitProblem = 'status 客户端超时'
        } elseif ($probe.parseError -ne '') {
            $script:LastWaitProblem = "status JSON 解析失败：$($probe.parseError)"
        } elseif ($probe.result.exitCode -eq 0) {
            $script:LastWaitProblem = 'status 输出为空或无法解析'
        } else {
            $script:LastWaitProblem = "status 退出码 $($probe.result.exitCode)：$($probe.result.stderr.Trim())"
        }
        Start-Sleep -Milliseconds 250
    }
    if ($script:LastWaitProblem -eq '') { $script:LastWaitProblem = '等待超时' }
    return $null
}

# 在私有桌面启动一个固定副本宿主，临时注入固定 worker/隔离根环境后恢复原环境。
function Start-HostOnPrivateDesktop(
    [string]$Label,
    [string]$Profile,
    [string]$Shortcut,
    [string]$IsolatedRoot,
    [bool]$Hidden = $true
) {
    $stdoutPath = Join-Path $script:RunDir "logs\$Label.stdout.log"
    $stderrPath = Join-Path $script:RunDir "logs\$Label.stderr.log"
    $argsList = @('start', '--profile', $Profile, '--shortcut', $Shortcut)
    if ($Hidden) { $argsList += '--hidden' }
    $argsList += @('--isolated-root', $IsolatedRoot)
    $oldWorker = [Environment]::GetEnvironmentVariable('RUNBA_SCRIPT_WORKER', 'Process')
    $oldIsolated = [Environment]::GetEnvironmentVariable('RUNBA_ISOLATED_ROOT', 'Process')
    try {
        [Environment]::SetEnvironmentVariable('RUNBA_SCRIPT_WORKER', $script:PinnedWorker, 'Process')
        [Environment]::SetEnvironmentVariable('RUNBA_ISOLATED_ROOT', $IsolatedRoot, 'Process')
        $proc = [RunbaP23.Native]::LaunchOnDesktop(
            $script:Desktop.Name,
            $script:PinnedRunba,
            [string[]]$argsList,
            $script:RunDir,
            $stdoutPath,
            $stderrPath)
    } finally {
        [Environment]::SetEnvironmentVariable('RUNBA_SCRIPT_WORKER', $oldWorker, 'Process')
        [Environment]::SetEnvironmentVariable('RUNBA_ISOLATED_ROOT', $oldIsolated, 'Process')
    }
    $info = [pscustomobject]@{
        Label = $Label
        Profile = $Profile
        Shortcut = $Shortcut
        IsolatedRoot = $IsolatedRoot
        Process = $proc
        Pid = [uint32]$proc.HostPid
        StdoutPath = $stdoutPath
        StderrPath = $stderrPath
        Closed = $false
        CloseKind = ''
    }
    $script:Hosts.Add($info)
    Write-Event -Kind 'host-launched' -Data @{ label = $Label; pid = $info.Pid; profile = $Profile; shortcut = $Shortcut; isolatedRoot = $IsolatedRoot; args = $argsList }
    return $info
}

# 等待宿主就绪并返回真实 status；失败时记录最后问题，不把超时误当成功。
function Wait-HostReady([object]$HostInfo, [int]$TimeoutSeconds = 30) {
    return Wait-HostStatus -HostInfo $HostInfo -TimeoutSeconds $TimeoutSeconds -Predicate {
        param($s)
        return ($s.running -eq $true) -and ($s.profile -eq $HostInfo.Profile)
    }
}

# 读取私有桌面中指定 PID 的可见窗口摘要；只查询本脚本创建的桌面，不枚举用户桌面。
function Get-VisibleWindowSummary([uint32]$ProcessId) {
    $windows = @($script:Desktop.GetVisibleWindows($ProcessId))
    $items = @()
    foreach ($w in $windows) {
        $items += [ordered]@{ hwnd = [int64]$w.Hwnd; pid = [uint32]$w.Pid; x = [int32]$w.X; y = [int32]$w.Y; width = [int32]$w.Width; height = [int32]$w.Height }
    }
    return $items
}

# 过滤 GPUI 主窗口（忽略约 50x50 的内部辅助窗口），并轮询等待显隐真实落到 OS 窗口。
function Wait-MainWindowState([uint32]$ProcessId, [bool]$ExpectedVisible, [int]$TimeoutMs = 4000) {
    $deadline = (Get-MonotonicSeconds) + ($TimeoutMs / 1000.0)
    $all = @()
    $main = @()
    while ($true) {
        $all = @(Get-VisibleWindowSummary -ProcessId $ProcessId)
        $main = @($all | Where-Object { ([int]$_.width -ge 100) -and ([int]$_.height -ge 100) })
        if ($ExpectedVisible -and $main.Count -gt 0) { return [pscustomobject]@{ Satisfied = $true; MainWindows = $main; AllWindows = $all } }
        if (-not $ExpectedVisible -and $main.Count -eq 0) { return [pscustomobject]@{ Satisfied = $true; MainWindows = $main; AllWindows = $all } }
        if ((Get-MonotonicSeconds) -ge $deadline) { return [pscustomobject]@{ Satisfied = $false; MainWindows = $main; AllWindows = $all } }
        Start-Sleep -Milliseconds 120
    }
}

# 判断窗口矩形是否完整落在工作区内，用于核对实际显示未越界。
function Test-RectInside([object]$Rect, [object]$WorkArea) {
    if ($null -eq $Rect -or $null -eq $WorkArea) { return $false }
    $rx = [int]$Rect.x; $ry = [int]$Rect.y; $rw = [int]$Rect.width; $rh = [int]$Rect.height
    $wx = [int]$WorkArea.x; $wy = [int]$WorkArea.y; $ww = [int]$WorkArea.width; $wh = [int]$WorkArea.height
    if ($rw -le 0 -or $rh -le 0 -or $ww -le 0 -or $wh -le 0) { return $false }
    return ($rx -ge $wx) -and ($ry -ge $wy) -and (($rx + $rw) -le ($wx + $ww)) -and (($ry + $rh) -le ($wy + $wh))
}

# 统计隔离根内文件列表与字节数，作为数据实际写入隔离目录的正面证据（不读取内容）。
function Get-DirectoryStats([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) {
        return [ordered]@{ exists = $false; fileCount = 0; bytes = 0; files = @() }
    }
    $files = @(Get-ChildItem -LiteralPath $Path -Recurse -File -Force -ErrorAction SilentlyContinue)
    $bytes = 0L
    $relative = @()
    foreach ($file in $files) {
        $bytes += [int64]$file.Length
        $rel = $file.FullName.Substring($Path.Length).TrimStart('\')
        if ($relative.Count -lt 120) { $relative += "$rel ($($file.Length))" }
    }
    return [ordered]@{
        exists = $true
        fileCount = $files.Count
        bytes = $bytes
        files = $relative
    }
}

# 严格删除隔离根并有限重试，处理 SQLite/日志句柄释放后的短暂占用。
function Remove-DirectoryStrict([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return $true }
    for ($attempt = 0; $attempt -lt 12; $attempt++) {
        try {
            Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction Stop
        } catch {
            Start-Sleep -Milliseconds 250
        }
        if (-not (Test-Path -LiteralPath $Path)) { return $true }
    }
    return (-not (Test-Path -LiteralPath $Path))
}

# 优雅退出指定宿主：调用 quit 等待退出、核对日志/Job/句柄，并记录关闭结果。
function Stop-HostGraceful([object]$HostInfo, [int]$TimeoutSeconds = 20) {
    $result = [ordered]@{
        label = $HostInfo.Label
        profile = $HostInfo.Profile
        attempted = $true
        quitTimedOut = $false
        quitExitCode = $null
        quitStdout = ''
        quitStderr = ''
        hostExited = $false
        hostExitCode = $null
        jobPidsAfterQuit = @()
        hostStdoutTail = ''
        hostStderrTail = ''
        cleanMarker = $false
        fallbackTerminateUsed = $false
        processHandleClosed = $false
        jobHandleClosed = $false
        handlesAllClosed = $false
        currentDesktopAfter = ''
    }
    $quit = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('quit', '--profile', $HostInfo.Profile) -TimeoutMs ($TimeoutSeconds * 1000) -WorkingDirectory $script:RunDir
    $result.quitTimedOut = $quit.timedOut
    $result.quitExitCode = $quit.exitCode
    $result.quitStdout = $quit.stdout.Trim()
    $result.quitStderr = $quit.stderr.Trim()
    $wait = $HostInfo.Process.WaitForExit($TimeoutSeconds * 1000)
    $result.hostExited = $wait.Exited
    if ($wait.Exited) { $result.hostExitCode = $wait.ExitCode }
    if (-not $wait.Exited) {
        $result.fallbackTerminateUsed = $true
        [void]$HostInfo.Process.TerminateJob()
        $after = $HostInfo.Process.WaitForExit(5000)
        $result.hostExited = $after.Exited
        if ($after.Exited) { $result.hostExitCode = $after.ExitCode }
    }
    try {
        $result.jobPidsAfterQuit = @($HostInfo.Process.QueryJobPids() | ForEach-Object { [uint32]$_ })
    } catch {
        $result.jobPidsAfterQuit = @()
    }
    $close = $HostInfo.Process.CloseResources()
    $result.processHandleClosed = $close.ProcessHandleClosed
    $result.jobHandleClosed = $close.JobHandleClosed
    $result.handlesAllClosed = $close.AllClosed
    $HostInfo.Closed = $true
    $HostInfo.CloseKind = if ($result.fallbackTerminateUsed) { 'fallback-terminate' } else { 'graceful' }
    $result.hostStdoutTail = Read-LogTail $HostInfo.StdoutPath
    $result.hostStderrTail = Read-LogTail $HostInfo.StderrPath
    $result.cleanMarker = ($result.hostStdoutTail -match '会话已有序退出') -and ($result.hostStdoutTail -match '清理=true')
    $result.currentDesktopAfter = [RunbaP23.Native]::GetCurrentDesktopName()
    Write-Event -Kind 'host-graceful-stop' -Data @{ label = $HostInfo.Label; exitCode = $result.hostExitCode; quitExitCode = $result.quitExitCode; cleanMarker = $result.cleanMarker }
    return $result
}

# 强制终止本次创建的宿主 Job 并关闭句柄，仅用于“异常退出后恢复”场景和最终兜底。
function Stop-HostForce([object]$HostInfo) {
    $result = [ordered]@{
        label = $HostInfo.Label
        profile = $HostInfo.Profile
        terminateOk = $false
        hostExited = $false
        hostExitCode = $null
        jobPidsAfterTerminate = @()
        processHandleClosed = $false
        jobHandleClosed = $false
        handlesAllClosed = $false
    }
    if ($HostInfo.Process.HostAlive()) {
        $result.terminateOk = $HostInfo.Process.TerminateJob()
    } else {
        $result.terminateOk = $true
    }
    $wait = $HostInfo.Process.WaitForExit(5000)
    $result.hostExited = $wait.Exited
    if ($wait.Exited) { $result.hostExitCode = $wait.ExitCode }
    try {
        $result.jobPidsAfterTerminate = @($HostInfo.Process.QueryJobPids() | ForEach-Object { [uint32]$_ })
    } catch {
        $result.jobPidsAfterTerminate = @()
    }
    $close = $HostInfo.Process.CloseResources()
    $result.processHandleClosed = $close.ProcessHandleClosed
    $result.jobHandleClosed = $close.JobHandleClosed
    $result.handlesAllClosed = $close.AllClosed
    $HostInfo.Closed = $true
    $HostInfo.CloseKind = 'forced-terminate'
    Write-Event -Kind 'host-force-stop' -Data @{ label = $HostInfo.Label; exitCode = $result.hostExitCode; terminateOk = $result.terminateOk }
    return $result
}

# 读取 JSON 报告并按字段存在性访问，避免 StrictMode 下缺失字段导致验收脚本崩溃。
function Read-JsonReport([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    try {
        return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -Depth 30
    } catch {
        return $null
    }
}

# 读取对象的可选 JSON 属性；缺失或不支持的对象返回 null，便于后续给出明确失败原因。
function Get-JsonPropertyValue([object]$Object, [string]$Name) {
    if ($null -eq $Object) { return $null }
    if ($Object -is [System.Collections.IDictionary]) {
        if ($Object.Contains($Name)) { return $Object[$Name] }
        return $null
    }
    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property) { return $null }
    return $property.Value
}

# 按必需检查名集合验证报告/清单：必需项不得缺失，所有实际项必须唯一且通过，允许后续追加通过项。
function Test-RequiredCheckSet([object]$Checks, [string[]]$RequiredNames, [string]$Label) {
    $items = @()
    if ($null -ne $Checks) { $items = @($Checks) }
    $required = @()
    if ($null -ne $RequiredNames) { $required = @($RequiredNames) }
    $requiredSet = @{}
    $invalid = @()
    $duplicates = @()
    $failed = @()
    $seen = @{}
    $presentRequired = @{}
    $passed = 0

    foreach ($name in $required) {
        $key = [string]$name
        if ([string]::IsNullOrWhiteSpace($key)) {
            $invalid += 'required-check-name-empty'
        } elseif ($requiredSet.ContainsKey($key)) {
            $invalid += "required-check-duplicate:$key"
        } else {
            $requiredSet[$key] = $true
        }
    }
    foreach ($item in $items) {
        $name = [string](Get-JsonPropertyValue $item 'name')
        if ([string]::IsNullOrWhiteSpace($name)) {
            $invalid += 'check-name-empty'
            continue
        }
        if ($seen.ContainsKey($name)) {
            $duplicates += $name
        } else {
            $seen[$name] = $true
        }
        if ($requiredSet.ContainsKey($name)) { $presentRequired[$name] = $true }
        $pass = Get-JsonPropertyValue $item 'pass'
        if (($pass -is [bool]) -and ($pass -eq $true)) {
            $passed += 1
        } else {
            $failed += $name
        }
    }
    $missing = @()
    foreach ($name in $required) {
        $key = [string]$name
        if (-not $presentRequired.ContainsKey($key)) { $missing += $key }
    }
    $extra = 0
    foreach ($key in $seen.Keys) {
        if (-not $requiredSet.ContainsKey([string]$key)) { $extra += 1 }
    }
    $valid = ($items.Count -gt 0) -and ($invalid.Count -eq 0) -and ($duplicates.Count -eq 0) -and ($failed.Count -eq 0) -and ($missing.Count -eq 0)
    $detail = "{0} checks={1} passed={2} required={3}/{4} extra={5}" -f $Label, $items.Count, $passed, $presentRequired.Count, $required.Count, $extra
    if (-not $valid) {
        if ($items.Count -eq 0) { $detail += '；checks为空' }
        if ($missing.Count -gt 0) { $detail += "；缺少必需检查：$($missing -join ',')" }
        if ($failed.Count -gt 0) { $detail += "；未通过检查：$($failed -join ',')" }
        if ($duplicates.Count -gt 0) { $detail += "；重复检查：$($duplicates -join ',')" }
        if ($invalid.Count -gt 0) { $detail += "；无效检查：$($invalid -join ',')" }
    }
    return [ordered]@{
        valid = $valid
        total = $items.Count
        passed = $passed
        requiredCount = $required.Count
        foundRequired = $presentRequired.Count
        extra = $extra
        missing = $missing
        failed = $failed
        duplicates = $duplicates
        invalid = $invalid
        detail = $detail
    }
}

# 严格核对截图身份、摘要、文件完整性与未登记 PNG；必需身份必须齐备，允许追加合法扩展截图。
function Test-ScreenshotManifest(
    [string]$ManifestPath,
    [string]$BaseDir,
    [string[]]$RequiredIdentities = @(),
    [string[]]$IdentityFields = @('file', 'scenario')
) {
    $failedResult = [ordered]@{
        valid = $false; count = 0; requiredCount = @($RequiredIdentities).Count; extra = 0
        missingRequired = @(); missingFiles = @(); badHash = @(); duplicates = @(); invalid = @(); orphans = @()
        detail = ''
    }
    if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
        $failedResult.detail = "缺少截图清单：$ManifestPath"
        return $failedResult
    }
    $manifest = Read-JsonReport $ManifestPath
    if ($null -eq $manifest) {
        $failedResult.detail = "截图清单 JSON 无法解析：$ManifestPath"
        return $failedResult
    }
    if (-not (Test-Path -LiteralPath $BaseDir -PathType Container)) {
        $failedResult.detail = "缺少截图目录：$BaseDir"
        return $failedResult
    }
    $rawScreenshots = Get-JsonPropertyValue $manifest 'screenshots'
    $screenshots = @()
    if ($null -ne $rawScreenshots) { $screenshots = @($rawScreenshots) }
    if ($screenshots.Count -eq 0) {
        $failedResult.detail = "截图清单为空：$ManifestPath"
        return $failedResult
    }
    $required = @()
    if ($null -ne $RequiredIdentities) { $required = @($RequiredIdentities) }
    $requiredSet = @{}
    $invalid = @()
    foreach ($name in $required) {
        $key = [string]$name
        if ([string]::IsNullOrWhiteSpace($key)) { $invalid += 'required-screenshot-empty' }
        elseif ($requiredSet.ContainsKey($key)) { $invalid += "required-screenshot-duplicate:$key" }
        else { $requiredSet[$key] = $true }
    }
    $baseFull = [System.IO.Path]::GetFullPath($BaseDir).TrimEnd('\', '/')
    $declaredFiles = @{}
    $declaredIdentities = @{}
    $missingFiles = @()
    $badHash = @()
    $duplicates = @()
    $presentRequired = @{}

    foreach ($shot in $screenshots) {
        $file = [string](Get-JsonPropertyValue $shot 'file')
        $leaf = if ($file -ne '') { [System.IO.Path]::GetFileName($file) } else { '' }
        $fileValid = ($file -ne '') -and ($leaf -eq $file) -and ($file -notmatch '^(.*[\\/].*|\.\.?)$')
        if (-not $fileValid) {
            $invalid += "file:$file"
        } else {
            $fileKey = $file.ToLowerInvariant()
            if ($declaredFiles.ContainsKey($fileKey)) { $duplicates += "file:$file" }
            else { $declaredFiles[$fileKey] = $true }
        }

        $identityParts = @()
        foreach ($field in $IdentityFields) {
            $value = [string](Get-JsonPropertyValue $shot $field)
            if ([string]::IsNullOrWhiteSpace($value)) { $invalid += "${file}:$field-empty" }
            $identityParts += $value
        }
        $identity = $identityParts -join '|'
        if ($identity -ne '' -and ($identityParts -notcontains '')) {
            if ($declaredIdentities.ContainsKey($identity)) { $duplicates += "identity:$identity" }
            else { $declaredIdentities[$identity] = $true }
            if ($requiredSet.ContainsKey($identity)) { $presentRequired[$identity] = $true }
        }

        $sha = [string](Get-JsonPropertyValue $shot 'sha256')
        if ($sha -notmatch '^[0-9a-fA-F]{64}$') { $invalid += "${file}:sha256-format" }
        foreach ($dimension in @('width', 'height')) {
            $dimensionValue = Get-JsonPropertyValue $shot $dimension
            if ($null -ne $dimensionValue) {
                $numeric = 0.0
                try { $numeric = [double]$dimensionValue } catch { $numeric = 0.0 }
                if ($numeric -le 0) { $invalid += "${file}:$dimension-invalid" }
            }
        }

        if ($fileValid) {
            $fileFull = [System.IO.Path]::GetFullPath((Join-Path $baseFull $file))
            $insideBase = $fileFull.StartsWith(($baseFull + [System.IO.Path]::DirectorySeparatorChar), [System.StringComparison]::OrdinalIgnoreCase)
            if (-not $insideBase) {
                $invalid += "${file}:path-outside"
            } elseif (-not (Test-Path -LiteralPath $fileFull -PathType Leaf)) {
                $missingFiles += $file
            } else {
                $actual = Get-Sha256Hex $fileFull
                if ($actual -ne $sha.ToLowerInvariant()) { $badHash += $file }
            }
        }
    }

    $missingRequired = @()
    foreach ($name in $required) {
        $key = [string]$name
        if (-not $presentRequired.ContainsKey($key)) { $missingRequired += $key }
    }
    $orphans = @()
    $pngFiles = @(Get-ChildItem -LiteralPath $baseFull -File -Filter '*.png' -ErrorAction SilentlyContinue)
    foreach ($png in $pngFiles) {
        if (-not $declaredFiles.ContainsKey($png.Name.ToLowerInvariant())) { $orphans += $png.Name }
    }
    $extra = 0
    foreach ($key in $declaredIdentities.Keys) {
        if (-not $requiredSet.ContainsKey([string]$key)) { $extra += 1 }
    }
    $valid = ($invalid.Count -eq 0) -and ($missingFiles.Count -eq 0) -and ($badHash.Count -eq 0) -and
        ($duplicates.Count -eq 0) -and ($missingRequired.Count -eq 0) -and ($orphans.Count -eq 0)
    $detail = "截图={0}（必需{1}/{2}，额外{3}）身份/摘要核验{4}" -f $screenshots.Count, $presentRequired.Count, $required.Count, $extra, $(if ($valid) { '通过' } else { '失败' })
    if (-not $valid) {
        if ($missingRequired.Count -gt 0) { $detail += "；缺少必需截图：$($missingRequired -join ',')" }
        if ($missingFiles.Count -gt 0) { $detail += "；缺少文件：$($missingFiles -join ',')" }
        if ($badHash.Count -gt 0) { $detail += "；哈希不符：$($badHash -join ',')" }
        if ($duplicates.Count -gt 0) { $detail += "；重复：$($duplicates -join ',')" }
        if ($orphans.Count -gt 0) { $detail += "；未登记PNG：$($orphans -join ',')" }
        if ($invalid.Count -gt 0) { $detail += "；字段无效：$($invalid -join ',')" }
    }
    return [ordered]@{
        valid = $valid
        count = $screenshots.Count
        requiredCount = $required.Count
        extra = $extra
        missingRequired = $missingRequired
        missingFiles = $missingFiles
        badHash = $badHash
        duplicates = $duplicates
        invalid = $invalid
        orphans = $orphans
        detail = $detail
    }
}

# 核对原始六包清单身份与 dist/artifacts 实际文件的大小和 SHA-256；六个必需包必须齐全，允许追加合法扩展项。
function Test-OfficialPluginSet([object]$Plugins, [string]$ArtifactsDir, [string[]]$RequiredIds) {
    $items = @()
    if ($null -ne $Plugins) { $items = @($Plugins) }
    $required = @()
    if ($null -ne $RequiredIds) { $required = @($RequiredIds) }
    $requiredSet = @{}
    $invalid = @()
    foreach ($id in $required) {
        $key = [string]$id
        if ([string]::IsNullOrWhiteSpace($key)) { $invalid += 'required-plugin-empty' }
        elseif ($requiredSet.ContainsKey($key)) { $invalid += "required-plugin-duplicate:$key" }
        else { $requiredSet[$key] = $true }
    }
    $seen = @{}
    $duplicates = @()
    $presentRequired = @{}
    $results = @()
    $validArtifacts = 0
    foreach ($plugin in $items) {
        $id = [string](Get-JsonPropertyValue $plugin 'id')
        $version = [string](Get-JsonPropertyValue $plugin 'version')
        $name = [string](Get-JsonPropertyValue $plugin 'name')
        $command = [string](Get-JsonPropertyValue $plugin 'command')
        $artifact = [string](Get-JsonPropertyValue $plugin 'artifact')
        $sha = [string](Get-JsonPropertyValue $plugin 'sha256')
        $sizeRaw = Get-JsonPropertyValue $plugin 'size'
        $size = 0L
        if ($null -ne $sizeRaw) { try { $size = [int64]$sizeRaw } catch { $size = 0L } }
        $pluginValid = $true
        if ([string]::IsNullOrWhiteSpace($id)) { $invalid += 'plugin-id-empty'; $pluginValid = $false }
        if ([string]::IsNullOrWhiteSpace($version)) { $invalid += "${id}:version-empty"; $pluginValid = $false }
        if ([string]::IsNullOrWhiteSpace($name)) { $invalid += "${id}:name-empty"; $pluginValid = $false }
        if ([string]::IsNullOrWhiteSpace($command)) { $invalid += "${id}:command-empty"; $pluginValid = $false }
        if ([string]::IsNullOrWhiteSpace($artifact)) { $invalid += "${id}:artifact-empty"; $pluginValid = $false }
        if ($sha -notmatch '^[0-9a-fA-F]{64}$') { $invalid += "${id}:sha256-format"; $pluginValid = $false }
        if ($size -le 0) { $invalid += "${id}:size-invalid"; $pluginValid = $false }
        if ($id -ne '') {
            if ($seen.ContainsKey($id)) { $duplicates += $id; $pluginValid = $false }
            else { $seen[$id] = $true }
            if ($requiredSet.ContainsKey($id)) { $presentRequired[$id] = $true }
        }
        $expectedLeaf = "$id-$version.runba"
        $leaf = if ($artifact -ne '') { [System.IO.Path]::GetFileName($artifact) } else { '' }
        if (($leaf -ne $expectedLeaf) -or ($artifact -match '(^|[\\/])\.\.([\\/]|$)') -or [System.IO.Path]::IsPathRooted($artifact)) {
            $invalid += "${id}:artifact-identity"
            $pluginValid = $false
        }
        $artifactPath = if ($leaf -ne '') { Join-Path $ArtifactsDir $leaf } else { '' }
        $exists = ($artifactPath -ne '') -and (Test-Path -LiteralPath $artifactPath -PathType Leaf)
        $actualHash = if ($exists) { Get-Sha256Hex $artifactPath } else { $null }
        $actualSize = if ($exists) { (Get-Item -LiteralPath $artifactPath).Length } else { 0L }
        $matches = $exists -and ($actualHash -eq $sha.ToLowerInvariant()) -and ($actualSize -eq $size)
        if (-not $matches) { $pluginValid = $false; $invalid += "${id}:artifact-mismatch" }
        if ($matches) { $validArtifacts += 1 }
        $results += [ordered]@{
            id = $id
            version = $version
            name = $name
            command = $command
            artifact = $artifactPath
            exists = $exists
            sha256 = $actualHash
            size = $actualSize
            matchesManifest = $matches
        }
    }
    $missingRequired = @()
    foreach ($id in $required) {
        $key = [string]$id
        if (-not $presentRequired.ContainsKey($key)) { $missingRequired += $key }
    }
    $valid = ($items.Count -gt 0) -and ($invalid.Count -eq 0) -and ($duplicates.Count -eq 0) -and ($missingRequired.Count -eq 0) -and ($validArtifacts -eq $items.Count)
    $detail = "插件={0}（必需{1}/{2}，产物匹配{3}/{4}）{5}" -f $items.Count, $presentRequired.Count, $required.Count, $validArtifacts, $items.Count, $(if ($valid) { '通过' } else { '失败' })
    if (-not $valid) {
        if ($missingRequired.Count -gt 0) { $detail += "；缺少必需插件：$($missingRequired -join ',')" }
        if ($duplicates.Count -gt 0) { $detail += "；重复插件：$($duplicates -join ',')" }
        if ($invalid.Count -gt 0) { $detail += "；无效项：$($invalid -join ',')" }
    }
    return [ordered]@{
        valid = $valid
        count = $items.Count
        requiredCount = $required.Count
        foundRequired = $presentRequired.Count
        validArtifacts = $validArtifacts
        missingRequired = $missingRequired
        duplicates = $duplicates
        invalid = $invalid
        artifacts = $results
        detail = $detail
    }
}

# 只读复用 P10/P17/P21 报告、截图清单与原始六包证据；按必需场景/身份/摘要核对并允许后续追加合法项。
function Test-ReusedEvidence([string]$Repo) {
    $workspaceRoot = Split-Path -Parent (Split-Path -Parent $Repo)
    $reportsDir = Join-Path $Repo 'target'
    $designRoot = Join-Path $workspaceRoot 'design'
    $evidence = [ordered]@{}

    $p10RequiredChecks = @(
        'real_process_start_toggle_rebind_quit', 'private_desktop_isolated', 'real_index_and_no_plugins', 'lazy_real_icon_cached',
        'real_pin_persisted_to_state', 'alias_search_returns_real_app', 'query_cancel_drops_stale_result', 'mouse_click_positions_query_caret',
        'action_menu_avoids_selected_item', 'refresh_keeps_selection_and_alias', 'refresh_removal_keeps_existing_selection', 'launch_success_runs_temp_app_and_hides',
        'reopen_restores_query_selection_and_history', 'launch_failure_keeps_window_with_recoverable_error', 'rescan_removes_stale_app_and_clears_error', 'persistence_written_without_error',
        'session_shutdown_clean'
    )
    $p10RequiredShots = @(
        'dark-home-real.png|dark|real-home-pinned', 'light-home-real.png|light|real-home-pinned', 'dark-search-alias.png|dark|real-search-alias', 'light-search-alias.png|light|real-search-alias',
        'dark-action-menu-real.png|dark|real-action-menu', 'dark-error-rescan.png|dark|real-launch-error', 'light-error-rescan.png|light|real-launch-error'
    )
    $p17MainRequiredChecks = @(
        'host_binary_hash_matches_expected', 'worker_binary_hash_matches_expected', 'cli_create_local_action', 'template_manifest_local_action',
        'cli_check_local_action', 'cli_test_local_action', 'cli_pack_local_action', 'cli_create_local_nsh',
        'template_manifest_local_nsh', 'cli_check_local_nsh', 'cli_test_local_nsh', 'cli_pack_local_nsh',
        'cli_create_local_script_v1', 'template_manifest_local_script_v1', 'cli_check_local_script_v1', 'cli_test_local_script_v1',
        'cli_pack_local_script_v1', 'cli_check_local_script_v2', 'cli_pack_local_script_v2', 'cli_check_local_script_bad',
        'cli_pack_local_script_bad', 'cli_create_market_action', 'template_manifest_market_action', 'cli_check_market_action',
        'cli_pack_market_action', 'cli_create_market_nsh', 'template_manifest_market_nsh', 'cli_check_market_nsh',
        'cli_pack_market_nsh', 'cli_create_market_script_v1', 'template_manifest_market_script_v1', 'cli_check_market_script_v1',
        'cli_test_market_script_v1', 'cli_pack_market_script_v1', 'cli_check_market_script_v2', 'cli_pack_market_script_v2',
        'cli_check_market_script_bad', 'cli_pack_market_script_bad', 'cli_install_local_action', 'cli_install_local_action_persisted',
        'cli_install_local_action_cleanup', 'cli_install_local_script_v1', 'cli_install_local_script_v1_persisted', 'cli_install_local_script_v1_cleanup',
        'cli_install_local_nsh', 'cli_install_local_nsh_persisted', 'cli_install_local_nsh_cleanup', 'local_action_preflight',
        'local_action_install_receipt', 'local_action_declared_actions', 'local_nsh_preflight', 'local_nsh_permission_gate',
        'local_nsh_install_receipt', 'local_nsh_nsh_session_opens', 'local_nsh_nsh_instance_active', 'local_nsh_nsh_host_storage',
        'local_nsh_nsh_stop_rejects_old_session', 'local_script_v1_preflight', 'local_script_v1_permission_gate', 'local_script_v1_install_receipt',
        'local_script_runs_real_worker', 'local_script_reuses_process_and_storage', 'local_update_preflight_diff', 'local_update_install_receipt',
        'local_update_advances_epoch_and_rejects_old', 'local_update_preserves_data', 'local_rollback_preflight_existing', 'local_rollback_error_fields',
        'local_rollback_restores_version_state_and_data', 'local_rollback_keeps_running_old_version', 'local_disable_removes_commands_and_keeps_data', 'local_uninstall_retains_data_and_removes_plugin',
        'local_reinstall_preflight', 'local_reinstall_permission_gate', 'local_reinstall_install_receipt', 'local_reinstall_keeps_retained_data_and_epoch',
        'local_engine_shutdown_cleanup', 'market_catalog_https_verified', 'market_action_market_preflight', 'market_action_market_install_receipt',
        'market_action_declared_actions', 'market_nsh_market_preflight', 'market_nsh_market_permission_gate', 'market_nsh_market_install_receipt',
        'market_nsh_nsh_session_opens', 'market_nsh_nsh_instance_active', 'market_nsh_nsh_host_storage', 'market_nsh_nsh_stop_rejects_old_session',
        'market_script_v1_market_preflight', 'market_script_v1_market_permission_gate', 'market_script_v1_market_install_receipt', 'market_script_v1_source_digest',
        'market_script_runs_real_worker', 'market_catalog_sequence_2_verified', 'market_update_preflight_diff', 'market_update_receipt',
        'market_update_advances_epoch_and_rejects_old', 'market_update_preserves_data', 'market_rollback_preflight_existing', 'market_rollback_error_fields',
        'market_rollback_restores_version_state_and_data', 'market_rollback_keeps_running_old_version', 'market_disable_removes_commands_and_keeps_data', 'market_uninstall_retains_data_and_removes_plugin',
        'market_reinstall_market_preflight', 'market_reinstall_market_permission_gate', 'market_reinstall_market_install_receipt', 'market_reinstall_keeps_retained_data_and_epoch',
        'market_engine_shutdown_cleanup', 'host_binary_hash_unchanged'
    )
    $p17DesktopRequiredChecks = @(
        'real_runba_process_default_composition', 'default_composition_single_host_engine', 'plugin_center_window_reachable', 'local_import_permission_preflight',
        'install_refreshes_plugin_commands', 'center_install_then_use_plugin_immediate', 'real_script_instant_uses_shared_host_services', 'instant_enter_records_history_and_hides',
        'reopen_restores_query_history_and_focus', 'context_only_on_selected_and_script_failure_recoverable', 'upgrade_bad_package_rolls_back_old_version', 'upgraded_script_version_executes',
        'settings_theme_applied_with_feedback', 'settings_shortcut_rebound_platform', 'settings_clear_history_updates_launcher_and_keeps_alias', 'settings_window_width_applied_to_real_window',
        'settings_alias_applied_to_live_search', 'disable_enable_uninstall_refresh_commands', 'launcher_runba_drop_opens_center_without_context_leak', 'nsh_package_installed_from_launcher_drop',
        'center_use_plugin_opens_real_nsh_panel_in_launcher', 'nsh_panel_back_closes_and_restores_layout', 'nsh_panel_return_restores_query_selection_and_focus', 'persistence_written_without_error',
        'session_shutdown_stops_plugins_and_cleans_up', 'restart_applies_persisted_theme_width_and_shortcut', 'restarted_session_shutdown_clean'
    )
    $p21DesktopRequiredChecks = @(
        'real_plugin_installed_and_commands_indexed', 'settings_targets_refresh_from_real_index_and_commands', 'global_shortcut_saved_aligned_with_platform', 'runtime_permissions_granted_via_settings',
        'custom_entries_created_and_targets_refreshed', 'independent_shortcut_saved_and_registered', 'appearance_theme_width_density_font_motion_applied', 'language_applied_immediately',
        'startup_setting_applied_and_failure_rolls_back', 'index_directory_and_ignore_pattern_applied', 'file_context_issued_as_handle_without_path', 'image_context_issued_as_handle_without_path',
        'custom_command_executes_structured_args', 'independent_shortcut_hotkey_executes_item', 'custom_web_and_text_actions_execute', 'privacy_history_switch_applies_immediately',
        'database_backup_created_via_real_view', 'settings_mutations_before_restore_applied', 'database_restore_rebuilds_host_and_restores_settings', 'restored_host_executes_custom_command_again',
        'session_shutdown_cleans_workers_and_resources'
    )
    $p21ManifestRequiredChecks = @(
        'private_desktop_isolated', 'initial_defaults_real_sqlite_and_plugin_list', 'window_default_viewport_1120x800', 'command_targets_injected_for_name_selection',
        'nav_click_opens_appearance', 'theme_dark_click_persisted_readback', 'appearance_font_density_width_motion_clicked', 'appearance_light_standard_restored',
        'language_english_clicked_resolves_ui', 'startup_intent_toggle_uses_isolated_port', 'shortcut_capture_records_combo_and_applies', 'shortcut_capture_esc_cancels_without_change',
        'shortcut_manual_edit_and_apply_clicked', 'shortcut_item_picker_search_capture_and_add', 'shortcut_conflict_keeps_old_and_offers_candidates', 'shortcut_conflict_suggestion_click_retries',
        'shortcut_reserved_capture_rejected_and_esc_cancels', 'search_directory_and_ignore_added_clicked', 'commands_web_search_added_clicked', 'commands_alias_picker_search_name_and_add',
        'privacy_history_toggle_clicked', 'privacy_clear_history_clicked_preserves_aliases_pins', 'plugins_developer_mode_toggle_clicked', 'plugin_runtime_permission_grant_clicked_real_p11',
        'plugin_permission_revoke_clicked_readback', 'config_export_clicked_writes_verified_file', 'config_import_clicked_roundtrip_without_permission_change', 'forged_permission_import_rejected_no_escalation',
        'config_create_backup_clicked', 'config_restore_defaults_clicked_with_backup', 'view_events_forwarded_for_desktop_wiring', 'window_resize_and_restore'
    )
    $p21RequiredShots = @(
        'dark-appearance.png|dark|appearance', 'light-appearance.png|light|appearance', 'light-general-en.png|light|general-english', 'dark-target-picker.png|dark|target-picker-search',
        'dark-shortcuts-conflict.png|dark|shortcuts-conflict', 'light-shortcuts.png|light|shortcuts-name-picker', 'dark-search.png|dark|search', 'dark-commands-alias.png|dark|commands-alias-name-picker',
        'dark-commands.png|dark|commands', 'dark-privacy.png|dark|privacy', 'dark-plugins.png|dark|plugins', 'dark-config.png|dark|config'
    )
    $officialRequiredChecks = @(
        'market_catalog_signature_verified', 'calculator_market_install', 'code-helper_market_install', 'password_market_install',
        'json-editor_market_install', 'qrcode_market_install', 'clipboard_market_install', 'clipboard_runtime_watch_granted',
        'calculator_window_ready', 'calculator_history_saved_to_storage', 'calculator_interaction_ui_changed', 'calculator_error_boundary_fallback',
        'calculator_safe_mode_diagnostic_ui_visible_text_buttons', 'host_safe_mode_diagnostic_ui_visible', 'calculator_safe_mode_recover_button_restores_ready', 'host_safe_mode_recover_button_usable',
        'calculator_error_boundary_safe_mode_and_recovery', 'calculator_failed_state_entered', 'calculator_failed_diagnostic_ui_visible_text_buttons', 'host_failed_diagnostic_ui_visible',
        'calculator_failed_recover_button_restores_ready', 'host_failed_recover_button_usable', 'code-helper_window_ready', 'code-helper_interaction_ui_changed',
        'code-helper_error_boundary_fallback', 'code-helper_safe_mode_diagnostic_ui_visible_text_buttons', 'code-helper_safe_mode_recover_button_restores_ready', 'password_window_ready',
        'password_generated_without_storage_or_logs', 'password_interaction_ui_changed', 'password_error_boundary_fallback', 'password_safe_mode_diagnostic_ui_visible_text_buttons',
        'password_safe_mode_recover_button_restores_ready', 'json-editor_window_ready', 'json-editor_interaction_ui_changed', 'json-editor_error_boundary_fallback',
        'json-editor_safe_mode_diagnostic_ui_visible_text_buttons', 'json-editor_safe_mode_recover_button_restores_ready', 'qrcode_window_ready', 'qrcode_interaction_ui_changed',
        'qrcode_error_boundary_fallback', 'qrcode_safe_mode_diagnostic_ui_visible_text_buttons', 'qrcode_safe_mode_recover_button_restores_ready', 'clipboard_window_ready',
        'clipboard_enable_starts_isolated_history_source', 'clipboard_interaction_ui_changed', 'clipboard_error_boundary_fallback', 'clipboard_safe_mode_diagnostic_ui_visible_text_buttons',
        'clipboard_safe_mode_recover_button_restores_ready', 'engine_shutdown_clean', 'p25f_market_catalog_signature_verified', 'p25f_real_qrcode_market_install',
        'p25f_qrcode_files_open_first_use_granted', 'p25f_ctrl_v_image_creates_tag_and_matches_qrcode_scan', 'p25f_qrcode_scan_panel_gets_clipboard_image_handle', 'p25f_qrcode_scan_valid_renders_after_handle_read',
        'p25f_ctrl_v_invalid_image_reissues_distinct_handle', 'p25f_qrcode_handle_read_distinguishes_valid_and_invalid_images', 'p25f_session_shutdown_cleans_resources'
    )
    $officialRequiredShots = @(
        'calculator-01-initial.png|calculator|initial-dark', 'calculator-02-history-saved.png|calculator|history-saved', 'calculator-03-error-safe-mode.png|calculator|error-safe-mode', 'calculator-04-error-failed.png|calculator|error-failed',
        'code-helper-01-initial.png|code-helper|initial-dark', 'code-helper-02-batch-result.png|code-helper|batch-result', 'code-helper-03-error-safe-mode.png|code-helper|error-safe-mode', 'password-01-initial.png|password|initial-dark',
        'password-02-generated.png|password|generated', 'password-03-error-safe-mode.png|password|error-safe-mode', 'json-editor-01-initial.png|json-editor|initial-dark', 'json-editor-02-minified.png|json-editor|minified',
        'json-editor-03-error-safe-mode.png|json-editor|error-safe-mode', 'qrcode-01-initial.png|qrcode|initial-dark', 'qrcode-02-content-updated.png|qrcode|content-updated', 'qrcode-03-error-safe-mode.png|qrcode|error-safe-mode',
        'clipboard-01-initial.png|clipboard|initial-dark', 'clipboard-02-enabled-history.png|clipboard|enabled-history', 'clipboard-03-error-safe-mode.png|clipboard|error-safe-mode', 'p25f-01-clipboard-image-tag.png|qrcode|clipboard-image-tag',
        'p25f-02-qrcode-scan-valid.png|qrcode|clipboard-image-scan-valid', 'p25f-03-qrcode-scan-invalid.png|qrcode|clipboard-image-scan-invalid'
    )
    $expectedPluginIds = @('runba.calculator', 'runba.code-helper', 'runba.password', 'runba.json-editor', 'runba.qrcode', 'runba.clipboard')

    # P10：必需检查和截图身份齐备，允许后续追加合法检查/截图。
    $p10Path = Join-Path $reportsDir 'p10-main.json'
    $p10 = Read-JsonReport $p10Path
    $p10ManifestPath = Join-Path $designRoot 'native-p10\manifest.json'
    $p10Manifest = Read-JsonReport $p10ManifestPath
    $p10Checks = Get-JsonPropertyValue $p10 'checks'
    $p10CheckSet = Test-RequiredCheckSet -Checks $p10Checks -RequiredNames $p10RequiredChecks -Label 'P10 report'
    $p10Shots = Test-ScreenshotManifest -ManifestPath $p10ManifestPath -BaseDir (Join-Path $designRoot 'native-p10') -RequiredIdentities $p10RequiredShots -IdentityFields @('file', 'theme', 'scenario')
    $p10ManifestCountsOk = $false
    if ($null -ne $p10Manifest) {
        $passedCount = Get-JsonPropertyValue $p10Manifest 'checksPassed'
        $totalCount = Get-JsonPropertyValue $p10Manifest 'checksTotal'
        if (($null -ne $passedCount) -and ($null -ne $totalCount)) {
            try { $p10ManifestCountsOk = ([int]$passedCount -eq [int]$totalCount) -and ([int]$passedCount -ge $p10RequiredChecks.Count) } catch { $p10ManifestCountsOk = $false }
        }
    }
    $p10Pass = ($null -ne $p10) -and ((Get-JsonPropertyValue $p10 'pass') -eq $true) -and $p10CheckSet.valid -and $p10ManifestCountsOk -and $p10Shots.valid
    Add-Check 'reuse_p10_acceptance' $p10Pass ("{0}；manifestCountsOk={1}；{2}；reportSha256={3}" -f $p10CheckSet.detail, $p10ManifestCountsOk, $p10Shots.detail, $(if (Test-Path $p10Path) { Get-Sha256Hex $p10Path } else { 'none' }))
    $evidence.p10 = [ordered]@{
        report = $p10Path
        reportSha256 = if (Test-Path $p10Path) { Get-Sha256Hex $p10Path } else { $null }
        pass = Get-JsonPropertyValue $p10 'pass'
        checks = $p10CheckSet.total
        requiredChecks = $p10CheckSet.requiredCount
        missingChecks = $p10CheckSet.missing
        failedChecks = $p10CheckSet.failed
        manifest = $p10ManifestPath
        manifestSha256 = if (Test-Path $p10ManifestPath) { Get-Sha256Hex $p10ManifestPath } else { $null }
        manifestCountsOk = $p10ManifestCountsOk
        screenshots = $p10Shots.count
        requiredScreenshots = $p10Shots.requiredCount
        missingScreenshots = $p10Shots.missingRequired
        screenshotsValid = $p10Shots.valid
    }

    # P17：后台与私有桌面报告均按必需场景名验证，允许追加扩展检查。
    $p17MainPath = Join-Path $reportsDir 'p17-main.json'
    $p17Main = Read-JsonReport $p17MainPath
    $p17DesktopPath = Join-Path $reportsDir 'p17-desktop-main.json'
    $p17Desktop = Read-JsonReport $p17DesktopPath
    $p17MainCheckSet = Test-RequiredCheckSet -Checks (Get-JsonPropertyValue $p17Main 'checks') -RequiredNames $p17MainRequiredChecks -Label 'P17 e2e'
    $p17DesktopCheckSet = Test-RequiredCheckSet -Checks (Get-JsonPropertyValue $p17Desktop 'checks') -RequiredNames $p17DesktopRequiredChecks -Label 'P17 desktop'
    $p17FailuresRaw = Get-JsonPropertyValue $p17Main 'failures'
    $p17MainFailures = @()
    if ($null -ne $p17FailuresRaw) { $p17MainFailures = @($p17FailuresRaw) }
    $p17Pass = ($null -ne $p17Main) -and ((Get-JsonPropertyValue $p17Main 'pass') -eq $true) -and $p17MainCheckSet.valid -and ($p17MainFailures.Count -eq 0) -and
        ($null -ne $p17Desktop) -and ((Get-JsonPropertyValue $p17Desktop 'pass') -eq $true) -and $p17DesktopCheckSet.valid
    Add-Check 'reuse_p17_acceptance' $p17Pass ("{0}；{1}；failures={2}；reportSha256={3}" -f $p17MainCheckSet.detail, $p17DesktopCheckSet.detail, $p17MainFailures.Count, $(if (Test-Path $p17MainPath) { Get-Sha256Hex $p17MainPath } else { 'none' }))
    $evidence.p17 = [ordered]@{
        mainReport = $p17MainPath
        mainReportSha256 = if (Test-Path $p17MainPath) { Get-Sha256Hex $p17MainPath } else { $null }
        mainChecks = $p17MainCheckSet.total
        mainRequiredChecks = $p17MainCheckSet.requiredCount
        mainMissingChecks = $p17MainCheckSet.missing
        mainPass = Get-JsonPropertyValue $p17Main 'pass'
        desktopReport = $p17DesktopPath
        desktopReportSha256 = if (Test-Path $p17DesktopPath) { Get-Sha256Hex $p17DesktopPath } else { $null }
        desktopChecks = $p17DesktopCheckSet.total
        desktopRequiredChecks = $p17DesktopCheckSet.requiredCount
        desktopMissingChecks = $p17DesktopCheckSet.missing
        desktopPass = Get-JsonPropertyValue $p17Desktop 'pass'
    }

    # P21：私有桌面报告与设置窗口清单都按必需场景名核对，设置截图按身份和摘要核对。
    $p21Path = Join-Path $reportsDir 'p21-desktop-main.json'
    $p21 = Read-JsonReport $p21Path
    $p21ManifestPath = Join-Path $designRoot 'native-settings\manifest.json'
    $p21Manifest = Read-JsonReport $p21ManifestPath
    $p21Shots = Test-ScreenshotManifest -ManifestPath $p21ManifestPath -BaseDir (Join-Path $designRoot 'native-settings') -RequiredIdentities $p21RequiredShots -IdentityFields @('file', 'theme', 'scenario')
    $p21CheckSet = Test-RequiredCheckSet -Checks (Get-JsonPropertyValue $p21 'checks') -RequiredNames $p21DesktopRequiredChecks -Label 'P21 desktop'
    $p21ManifestCheckSet = Test-RequiredCheckSet -Checks (Get-JsonPropertyValue $p21Manifest 'checks') -RequiredNames $p21ManifestRequiredChecks -Label 'P21 settings'
    $p21ManifestCountsOk = $false
    if ($null -ne $p21Manifest) {
        $passedCount = Get-JsonPropertyValue $p21Manifest 'checksPassed'
        $totalCount = Get-JsonPropertyValue $p21Manifest 'checksTotal'
        if (($null -ne $passedCount) -and ($null -ne $totalCount)) {
            try { $p21ManifestCountsOk = ([int]$passedCount -eq $p21ManifestCheckSet.passed) -and ([int]$totalCount -eq $p21ManifestCheckSet.total) } catch { $p21ManifestCountsOk = $false }
        }
    }
    $p21Pass = ($null -ne $p21) -and ((Get-JsonPropertyValue $p21 'pass') -eq $true) -and $p21CheckSet.valid -and
        ($null -ne $p21Manifest) -and ((Get-JsonPropertyValue $p21Manifest 'pass') -eq $true) -and $p21ManifestCheckSet.valid -and $p21ManifestCountsOk -and $p21Shots.valid
    Add-Check 'reuse_p21_acceptance' $p21Pass ("{0}；{1}；manifestCountsOk={2}；{3}；reportSha256={4}" -f $p21CheckSet.detail, $p21ManifestCheckSet.detail, $p21ManifestCountsOk, $p21Shots.detail, $(if (Test-Path $p21Path) { Get-Sha256Hex $p21Path } else { 'none' }))
    $evidence.p21 = [ordered]@{
        report = $p21Path
        reportSha256 = if (Test-Path $p21Path) { Get-Sha256Hex $p21Path } else { $null }
        pass = Get-JsonPropertyValue $p21 'pass'
        checks = $p21CheckSet.total
        requiredChecks = $p21CheckSet.requiredCount
        missingChecks = $p21CheckSet.missing
        manifest = $p21ManifestPath
        manifestSha256 = if (Test-Path $p21ManifestPath) { Get-Sha256Hex $p21ManifestPath } else { $null }
        manifestChecks = $p21ManifestCheckSet.total
        manifestRequiredChecks = $p21ManifestCheckSet.requiredCount
        manifestMissingChecks = $p21ManifestCheckSet.missing
        manifestCountsOk = $p21ManifestCountsOk
        screenshots = $p21Shots.count
        requiredScreenshots = $p21Shots.requiredCount
        missingScreenshots = $p21Shots.missingRequired
        screenshotsValid = $p21Shots.valid
    }

    # 原始六包：必需场景检查 + 必需截图身份/摘要 + 必需六包 ID/产物完整性；允许后续追加合法项。
    $officialManifestPath = Join-Path $designRoot 'native-official\manifest.json'
    $official = Read-JsonReport $officialManifestPath
    $officialShots = Test-ScreenshotManifest -ManifestPath $officialManifestPath -BaseDir (Join-Path $designRoot 'native-official') -RequiredIdentities $officialRequiredShots -IdentityFields @('file', 'plugin', 'scenario')
    $officialCheckSet = Test-RequiredCheckSet -Checks (Get-JsonPropertyValue $official 'checks') -RequiredNames $officialRequiredChecks -Label 'official'
    $artifactsDir = Join-Path $workspaceRoot 'code\runba-plugins\dist\artifacts'
    $officialPluginSet = Test-OfficialPluginSet -Plugins (Get-JsonPropertyValue $official 'plugins') -ArtifactsDir $artifactsDir -RequiredIds $expectedPluginIds
    $officialDefectsRaw = Get-JsonPropertyValue $official 'defects'
    $officialDefects = @()
    if ($null -ne $officialDefectsRaw) { $officialDefects = @($officialDefectsRaw) }
    $officialPass = ($null -ne $official) -and ((Get-JsonPropertyValue $official 'pass') -eq $true) -and $officialCheckSet.valid -and
        $officialShots.valid -and $officialPluginSet.valid -and ($officialDefects.Count -eq 0)
    Add-Check 'reuse_official_six_plugin_evidence' $officialPass ("pass={0}；{1}；{2}；{3}；defects={4}；manifestSha256={5}" -f (Get-JsonPropertyValue $official 'pass'), $officialCheckSet.detail, $officialShots.detail, $officialPluginSet.detail, $officialDefects.Count, $(if (Test-Path $officialManifestPath) { Get-Sha256Hex $officialManifestPath } else { 'none' }))
    $evidence.official = [ordered]@{
        manifest = $officialManifestPath
        manifestSha256 = if (Test-Path $officialManifestPath) { Get-Sha256Hex $officialManifestPath } else { $null }
        pass = Get-JsonPropertyValue $official 'pass'
        checks = $officialCheckSet.total
        requiredChecks = $officialCheckSet.requiredCount
        missingChecks = $officialCheckSet.missing
        failedChecks = $officialCheckSet.failed
        plugins = $officialPluginSet.count
        requiredPlugins = $officialPluginSet.requiredCount
        missingPlugins = $officialPluginSet.missingRequired
        idsMatch = ($officialPluginSet.missingRequired.Count -eq 0) -and ($officialPluginSet.duplicates.Count -eq 0)
        screenshots = $officialShots.count
        requiredScreenshots = $officialShots.requiredCount
        missingScreenshots = $officialShots.missingRequired
        screenshotsValid = $officialShots.valid
        artifactsValid = $officialPluginSet.valid
        artifacts = $officialPluginSet.artifacts
        defects = $officialDefects.Count
    }
    return $evidence
}

$exitCode = 2
$startedMonotonic = Get-MonotonicSeconds
$script:StartedUtc = Get-UtcNowText
try {
    $repo = Resolve-RepoRoot -Explicit $RepoRoot
    $scriptPath = (Resolve-Path -LiteralPath $PSCommandPath).Path
    $defaultRunba = Join-Path $repo 'target\release\runba.exe'
    $defaultWorker = Join-Path $repo 'target\release\runba-script-worker.exe'
    $sourceRunba = if ($RunbaBin -ne '') { Require-Binary $RunbaBin 'Release runba' } else { Require-Binary $defaultRunba 'Release runba' }
    $sourceWorker = if ($WorkerBin -ne '') { Require-Binary $WorkerBin 'Release runba-script-worker' } else { Require-Binary $defaultWorker 'Release runba-script-worker' }
    $sourcePluginHost = Join-Path $repo 'target\release\runba-plugin-host.exe'
    if ($script:RunDir -eq $null) {
        $runId = 'p23w-' + [DateTime]::UtcNow.ToString('yyyyMMddHHmmss', $script:Invariant) + '-pid' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
        $script:RunDir = Join-Path $env:TEMP "runba-$runId"
        if ($script:RunDir.StartsWith((Join-Path $repo 'target\soak'), [System.StringComparison]::OrdinalIgnoreCase)) {
            throw '验收运行目录不得位于 target/soak'
        }
        $script:ReportPath = if ($Report -ne '') { [System.IO.Path]::GetFullPath($Report) } else { Join-Path $env:TEMP "runba-$runId-report.json" }
    }
    New-Item -ItemType Directory -Force -Path (Join-Path $script:RunDir 'bin'), (Join-Path $script:RunDir 'logs') | Out-Null
    $script:Events = [System.IO.StreamWriter]::new((Join-Path $script:RunDir 'events.ndjson'), $false, $script:Utf8NoBom)
    $script:Events.AutoFlush = $true

    $script:PinnedRunba = Join-Path $script:RunDir 'bin\runba.exe'
    $script:PinnedWorker = Join-Path $script:RunDir 'bin\runba-script-worker.exe'
    # 并行任务可能重建 target/release：复制后回读源文件，确认两个副本取自同一稳定快照，否则重试。
    $snapshotStable = $false
    for ($attempt = 1; $attempt -le 5; $attempt += 1) {
        $script:RumbaInfo = Copy-PinnedBinary -Source $sourceRunba -Destination $script:PinnedRunba -Label 'Release runba'
        $script:WorkerInfo = Copy-PinnedBinary -Source $sourceWorker -Destination $script:PinnedWorker -Label 'Release runba-script-worker'
        $sourceRunbaNow = Get-Sha256Hex $sourceRunba
        $sourceWorkerNow = Get-Sha256Hex $sourceWorker
        if (($sourceRunbaNow -eq $script:RumbaInfo.pinnedSha256Before) -and ($sourceWorkerNow -eq $script:WorkerInfo.pinnedSha256Before)) {
            $snapshotStable = $true
            break
        }
        Start-Sleep -Milliseconds 500
    }
    if (-not $snapshotStable) {
        throw 'target/release 的 runba/worker 在复制期间持续变化，无法取得一致的固定副本快照'
    }
    $pluginHostInfo = [ordered]@{
        path = $sourcePluginHost
        exists = Test-Path -LiteralPath $sourcePluginHost -PathType Leaf
        sha256 = if (Test-Path -LiteralPath $sourcePluginHost -PathType Leaf) { Get-Sha256Hex $sourcePluginHost } else { $null }
        length = if (Test-Path -LiteralPath $sourcePluginHost -PathType Leaf) { (Get-Item -LiteralPath $sourcePluginHost).Length } else { 0 }
        usedByLauncher = $false
        note = '主程序内嵌插件宿主库；runba-plugin-host.exe 仅用于 P17/CLI 桥证据，本次不启动'
    }

    $osInfo = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction SilentlyContinue
    $script:DesktopBefore = [RunbaP23.Native]::GetCurrentDesktopName()
    $script:DesktopName = 'RunbaP23w-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    $gitHead = ''
    $gitBranch = ''
    try {
        $gitHead = (& git -C $repo rev-parse HEAD 2>$null).Trim()
        $gitBranch = (& git -C $repo rev-parse --abbrev-ref HEAD 2>$null).Trim()
    } catch { }
    $script:Environment = [ordered]@{
        os = 'windows'
        arch = if ($env:PROCESSOR_ARCHITECTURE) { $env:PROCESSOR_ARCHITECTURE } else { [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() }
        osVersion = [System.Environment]::OSVersion.VersionString
        osCaption = if ($null -ne $osInfo) { [string]$osInfo.Caption } else { '' }
        osBuild = if ($null -ne $osInfo) { [string]$osInfo.BuildNumber } else { '' }
        pwshVersion = $PSVersionTable.PSVersion.ToString()
        dotnetVersion = [System.Runtime.InteropServices.RuntimeInformation]::FrameworkDescription
        repo = $repo
        script = $scriptPath
        scriptSha256 = Get-Sha256Hex $scriptPath
        gitHead = $gitHead
        gitBranch = $gitBranch
        currentDesktopBefore = $script:DesktopBefore
        windowStation = [RunbaP23.Native]::GetCurrentWindowStationName()
        targetSoakTouched = $false
        startedUtc = $script:StartedUtc
    }
    Write-Event -Kind 'manifest' -Data @{ runDir = $script:RunDir; desktop = $script:DesktopName; profileA = $script:ProfileA; shortcutA = $script:ShortcutA }

    # 版本与 CLI 表面：只调用短命令，不显示窗口。
    $versionRes = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('--version') -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $helpRes = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('--help') -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $versionOk = (-not $versionRes.timedOut) -and ($versionRes.exitCode -eq 0) -and ($versionRes.stdout.Trim() -eq 'runba 0.1.0')
    $helpText = $helpRes.stdout + $helpRes.stderr
    $helpOk = (-not $helpRes.timedOut) -and ($helpRes.exitCode -eq 0) -and ($helpText -match 'toggle') -and ($helpText -match 'rebind') -and ($helpText -match 'status') -and ($helpText -match '--isolated-root')
    Add-Check 'release_cli_version_help' ($versionOk -and $helpOk) ("version={0} exit={1}；helpExit={2} 包含 toggle/rebind/status/--isolated-root" -f $versionRes.stdout.Trim(), $versionRes.exitCode, $helpRes.exitCode)
    Add-Check 'pinned_release_binaries_snapshot' (
        ($script:RumbaInfo.sourceSha256 -eq $script:RumbaInfo.pinnedSha256Before) -and
        ($script:WorkerInfo.sourceSha256 -eq $script:WorkerInfo.pinnedSha256Before) -and
        ($script:RumbaInfo.sourceLength -gt 0) -and ($script:WorkerInfo.sourceLength -gt 0)
    ) ("runbaSha256={0} lastWrite={1}；workerSha256={2} lastWrite={3}；runbaMatchesP22Doc={4} workerMatchesP22Doc={5}" -f $script:RumbaInfo.sourceSha256, $script:RumbaInfo.sourceLastWriteUtc, $script:WorkerInfo.sourceSha256, $script:WorkerInfo.sourceLastWriteUtc, ($script:RumbaInfo.sourceSha256 -eq $p22RunbaHash), ($script:WorkerInfo.sourceSha256 -eq $p22WorkerHash))

    # 只读复用已有验收与原始六包证据；记录其当前 SHA-256，避免后续复跑无法追溯。
    $script:ReusedEvidence = Test-ReusedEvidence -Repo $repo

    # 创建本次唯一私有桌面；不切换当前用户桌面，所有宿主都启动在该桌面。
    $script:Desktop = [RunbaP23.Native]::CreatePrivateDesktop($script:DesktopName)
    Add-Check 'private_desktop_created_without_switch' (
        ($script:Desktop.Name -eq $script:DesktopName) -and
        ([RunbaP23.Native]::GetCurrentDesktopName() -eq $script:DesktopBefore)
    ) ("privateDesktop={0} currentDesktop={1} windowStation={2}" -f $script:Desktop.Name, [RunbaP23.Native]::GetCurrentDesktopName(), $script:Environment.windowStation)

    # 唯一 profile 与隔离根，避免与并行任务、正式数据或 P22 长测冲突。
    $stamp = [DateTime]::UtcNow.ToString('yyyyMMddHHmmss', $script:Invariant)
    $suffix = [Guid]::NewGuid().ToString('N').Substring(0, 6)
    $script:ProfileA = "p23w-a-$stamp-$suffix"
    $script:ProfileB = "p23w-b-$stamp-$suffix"
    $script:ProfileGuard = "p23w-g-$stamp-$suffix"
    $script:IsolatedRootA = Join-Path $script:RunDir 'isolated-root-a'
    $script:IsolatedRootB = Join-Path $script:RunDir 'isolated-root-b'
    $script:IsolatedRootGuard = Join-Path $script:RunDir 'isolated-root-guard'

    # 1. 首次隐藏启动。
    $hostA = Start-HostOnPrivateDesktop -Label 'host-a' -Profile $script:ProfileA -Shortcut $script:ShortcutA -IsolatedRoot $script:IsolatedRootA -Hidden $true
    $statusA = Wait-HostReady -HostInfo $hostA -TimeoutSeconds 30
    if ($null -eq $statusA) {
        Add-Check 'start_hidden_ready' $false ("宿主 A 未就绪：{0}；stdout={1}；stderr={2}" -f $script:LastWaitProblem, (Read-LogTail $hostA.StdoutPath 2000), (Read-LogTail $hostA.StderrPath 2000))
        throw [System.OperationCanceledException]::new('宿主 A 启动未就绪')
    }
    $expectedShortcut = 'Ctrl+Alt+Shift+F11'
    $startOk = ($statusA.running -eq $true) -and ([uint32]$statusA.pid -eq [uint32]$hostA.Pid) -and ($statusA.profile -eq $script:ProfileA) -and
        ($statusA.version -eq '0.1.0') -and ($statusA.visible -eq $false) -and
        ($statusA.shortcut.state -eq 'active') -and ($statusA.shortcut.active -eq $expectedShortcut) -and ($statusA.shortcut.requested -eq $expectedShortcut) -and
        ($null -eq $statusA.lastPlacement) -and ($statusA.tray.available -eq $false) -and (-not [string]::IsNullOrWhiteSpace([string]$statusA.tray.reason)) -and
        (@($statusA.fallbackEntries) -contains 'runba toggle') -and (@($statusA.fallbackEntries) -contains 'runba rebind <快捷键>')
    Add-Check 'start_hidden_ready' $startOk ("pid={0} profile={1} version={2} visible={3} shortcut={4}/{5} tray={6}({7}) fallback={8}" -f $statusA.pid, $statusA.profile, $statusA.version, $statusA.visible, $statusA.shortcut.state, $statusA.shortcut.active, $statusA.tray.available, $statusA.tray.reason, (@($statusA.fallbackEntries) -join '|'))

    # 隔离目录：数据只落在唯一 --isolated-root 下（apps + runba-test 四目录 + SQLite）。
    $rootStats1 = Get-DirectoryStats $script:IsolatedRootA
    $expectedDirs = @('apps', 'runba-test\config', 'runba-test\data', 'runba-test\cache', 'runba-test\logs')
    $missingDirs = @($expectedDirs | Where-Object { -not (Test-Path -LiteralPath (Join-Path $script:IsolatedRootA $_) -PathType Container) })
    $dbPathA = Join-Path $script:IsolatedRootA 'runba-test\data\runba.sqlite3'
    $isolationOk = $rootStats1.exists -and ($rootStats1.fileCount -gt 0) -and ($missingDirs.Count -eq 0) -and (Test-Path -LiteralPath $dbPathA -PathType Leaf)
    Add-Check 'isolated_root_layout_and_writes' $isolationOk ("root={0} files={1} bytes={2} missingDirs={3} dbExists={4} filesSample={5}" -f $script:IsolatedRootA, $rootStats1.fileCount, $rootStats1.bytes, ($missingDirs -join ','), (Test-Path -LiteralPath $dbPathA -PathType Leaf), (@($rootStats1.files | Select-Object -First 8) -join '; '))

    # 保持 Alt+Space 被占用（若系统已占用则由该 guard 记录冲突），使后续启动设置默认值无法覆盖 CLI 测试快捷键，保证可复跑。
    $hostGuard = Start-HostOnPrivateDesktop -Label 'host-guard' -Profile $script:ProfileGuard -Shortcut $script:ShortcutGuard -IsolatedRoot $script:IsolatedRootGuard -Hidden $true
    $script:GuardStatus = Wait-HostReady -HostInfo $hostGuard -TimeoutSeconds 30
    if ($null -eq $script:GuardStatus) {
        Add-Check 'default_shortcut_guard_ready' $false ("guard 未就绪：{0}；stdout={1}；stderr={2}" -f $script:LastWaitProblem, (Read-LogTail $hostGuard.StdoutPath 2000), (Read-LogTail $hostGuard.StderrPath 2000))
        throw [System.OperationCanceledException]::new('默认快捷键 guard 未就绪')
    }
    Add-Check 'default_shortcut_guard_ready' (($script:GuardStatus.running -eq $true) -and ([uint32]$script:GuardStatus.pid -eq [uint32]$hostGuard.Pid) -and ($script:GuardStatus.shortcut.requested -eq 'Alt+Space')) ("guard pid={0} state={1} active={2} reason={3}（仅用于环境控制与证据记录）" -f $hostGuard.Pid, $script:GuardStatus.shortcut.state, $script:GuardStatus.shortcut.active, $script:GuardStatus.shortcut.reason)

    # 2. 二次实例：同 profile 的第二进程只转发 show，不产生新宿主 PID。
    $second = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('start', '--profile', $script:ProfileA, '--shortcut', $script:ShortcutA, '--hidden', '--isolated-root', $script:IsolatedRootA) -TimeoutMs 15000 -WorkingDirectory $script:RunDir
    $afterSecond = Wait-HostStatus -HostInfo $hostA -TimeoutSeconds 20 -Predicate { param($s) return $s.visible -eq $true }
    $winAfterSecond = if ($null -ne $afterSecond) { Wait-MainWindowState -ProcessId $hostA.Pid -ExpectedVisible $true -TimeoutMs 4000 } else { [pscustomobject]@{ Satisfied = $false; MainWindows = @(); AllWindows = @() } }
    $secondOk = (-not $second.timedOut) -and ($second.exitCode -eq 0) -and ($second.stdout -match '已在运行') -and ($second.stdout -match '转发显示请求') -and
        ($null -ne $afterSecond) -and ([uint32]$afterSecond.pid -eq [uint32]$hostA.Pid) -and ($hostA.Process.HostAlive() -eq $true) -and
        ($afterSecond.visible -eq $true) -and ($null -ne $afterSecond.visibleRect) -and ($null -ne $afterSecond.lastPlacement) -and
        (Test-RectInside $afterSecond.visibleRect $afterSecond.lastPlacement.workArea) -and $winAfterSecond.Satisfied
    Add-Check 'second_instance_forwards_show' $secondOk ("clientExit={0} stdout={1} pid={2} visible={3} mainVisibleWindows={4} allVisibleWindows={5} visibleRect={6} workArea={7}" -f $second.exitCode, $second.stdout.Trim(), $(if ($null -ne $afterSecond) { $afterSecond.pid } else { 'null' }), $(if ($null -ne $afterSecond) { $afterSecond.visible } else { 'null' }), @($winAfterSecond.MainWindows).Count, @($winAfterSecond.AllWindows).Count, ($afterSecond.visibleRect | ConvertTo-Json -Compress -Depth 5), ($afterSecond.lastPlacement.workArea | ConvertTo-Json -Compress -Depth 5))

    # 3. 不同 profile 的控制命令必须报可恢复错误，且不影响 A。
    $wrongStatus = Invoke-StatusRequest -Profile ("p23w-missing-" + $suffix)
    $wrongToggle = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('toggle', '--profile', ("p23w-missing-" + $suffix)) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $wrongQuit = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('quit', '--profile', ("p23w-missing-" + $suffix)) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $wrongRebind = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('rebind', 'Ctrl+Alt+Shift+F12', '--profile', ("p23w-missing-" + $suffix)) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $stillA = Invoke-StatusRequest -Profile $script:ProfileA
    $isolationCommandsOk = ($wrongStatus.result.exitCode -ne 0) -and ($wrongStatus.result.stderr -match '没有找到运行中的 Runba 实例') -and ($wrongStatus.result.stderr -match '恢复操作') -and
        ($wrongToggle.exitCode -ne 0) -and ($wrongToggle.stderr -match '没有找到运行中的 Runba 实例') -and
        ($wrongRebind.exitCode -ne 0) -and ($wrongRebind.stderr -match '没有找到运行中的 Runba 实例') -and
        ($wrongQuit.exitCode -eq 0) -and ($wrongQuit.stdout -match '未运行') -and
        ($null -ne $stillA.status) -and ([uint32]$stillA.status.pid -eq [uint32]$hostA.Pid) -and ($stillA.status.visible -eq $true)
    Add-Check 'profile_isolation_and_recoverable_errors' $isolationCommandsOk ("wrongStatusExit={0} wrongToggleExit={1} wrongRebindExit={2} wrongQuitExit={3} quitStdout={4} A仍然pid={5} visible={6}" -f $wrongStatus.result.exitCode, $wrongToggle.exitCode, $wrongRebind.exitCode, $wrongQuit.exitCode, $wrongQuit.stdout.Trim(), $(if ($null -ne $stillA.status) { $stillA.status.pid } else { 'null' }), $(if ($null -ne $stillA.status) { $stillA.status.visible } else { 'null' }))

    # 4. toggle 真实隐藏/显示并核对私有桌面窗口与焦点安全字段。
    $hideToggle = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('toggle', '--profile', $script:ProfileA) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $afterHide = $null
    if (-not $hideToggle.timedOut -and $hideToggle.exitCode -eq 0) {
        try { $afterHide = $hideToggle.stdout | ConvertFrom-Json -Depth 20 } catch { $afterHide = $null }
    }
    $winHidden = if ($null -ne $afterHide) { Wait-MainWindowState -ProcessId $hostA.Pid -ExpectedVisible $false -TimeoutMs 4000 } else { [pscustomobject]@{ Satisfied = $false; MainWindows = @(); AllWindows = @() } }
    $focusOnHide = if ($null -ne $afterHide) { $afterHide.lastFocusRestore } else { $null }
    $hideOk = (-not $hideToggle.timedOut) -and ($hideToggle.exitCode -eq 0) -and ($null -ne $afterHide) -and ($afterHide.visible -eq $false) -and ($null -eq $afterHide.visibleRect) -and
        $winHidden.Satisfied -and ($null -ne $focusOnHide) -and ($focusOnHide.restored -ne $true) -and (-not [string]::IsNullOrWhiteSpace([string]$focusOnHide.reason))
    Add-Check 'toggle_hide_updates_real_window' $hideOk ("toggleExit={0} visible={1} visibleRect={2} mainVisibleWindows={3} smallHelperWindows={4} focusRecord={5}" -f $hideToggle.exitCode, $(if ($null -ne $afterHide) { $afterHide.visible } else { 'null' }), ($afterHide.visibleRect | ConvertTo-Json -Compress -Depth 5), @($winHidden.MainWindows).Count, @($winHidden.AllWindows).Count, ($focusOnHide | ConvertTo-Json -Compress -Depth 5))

    $showToggle = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('toggle', '--profile', $script:ProfileA) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $afterShow = $null
    if (-not $showToggle.timedOut -and $showToggle.exitCode -eq 0) {
        try { $afterShow = $showToggle.stdout | ConvertFrom-Json -Depth 20 } catch { $afterShow = $null }
    }
    $winShown = if ($null -ne $afterShow) { Wait-MainWindowState -ProcessId $hostA.Pid -ExpectedVisible $true -TimeoutMs 4000 } else { [pscustomobject]@{ Satisfied = $false; MainWindows = @(); AllWindows = @() } }
    $showOk = (-not $showToggle.timedOut) -and ($showToggle.exitCode -eq 0) -and ($null -ne $afterShow) -and ($afterShow.visible -eq $true) -and
        ($null -ne $afterShow.visibleRect) -and ($null -ne $afterShow.lastPlacement) -and (Test-RectInside $afterShow.visibleRect $afterShow.lastPlacement.workArea) -and
        $winShown.Satisfied -and ($afterShow.shortcut.state -eq 'active') -and ($afterShow.shortcut.active -eq $expectedShortcut)
    Add-Check 'toggle_show_restores_visible_window' $showOk ("toggleExit={0} visible={1} mainVisibleWindows={2} allVisibleWindows={3} visibleRect={4} placement={5}" -f $showToggle.exitCode, $(if ($null -ne $afterShow) { $afterShow.visible } else { 'null' }), @($winShown.MainWindows).Count, @($winShown.AllWindows).Count, ($afterShow.visibleRect | ConvertTo-Json -Compress -Depth 5), ($afterShow.lastPlacement | ConvertTo-Json -Compress -Depth 5))

    # 5. 同私有桌面第二 profile 占用相同全局快捷键，验证真实冲突、备用入口和改键事务。
    $hostB = Start-HostOnPrivateDesktop -Label 'host-b' -Profile $script:ProfileB -Shortcut $script:ShortcutA -IsolatedRoot $script:IsolatedRootB -Hidden $true
    $statusBConflict = Wait-HostReady -HostInfo $hostB -TimeoutSeconds 30
    # 等待后台初始化与首次设置应用稳定后再读取冲突状态，避免只看到 IPC 刚就绪的瞬时快照。
    Start-Sleep -Milliseconds 1500
    $bSettled = Invoke-StatusRequest -Profile $script:ProfileB
    if ($null -ne $bSettled.status -and ([uint32]$bSettled.status.pid -eq [uint32]$hostB.Pid)) { $statusBConflict = $bSettled.status }
    $aStillActive = Invoke-StatusRequest -Profile $script:ProfileA
    $suggestions = @(if ($null -ne $statusBConflict) { $statusBConflict.shortcut.suggestions })
    $trayB = if ($null -ne $statusBConflict) { $statusBConflict.tray } else { $null }
    $conflictOk = ($null -ne $statusBConflict) -and ($statusBConflict.running -eq $true) -and ([uint32]$statusBConflict.pid -eq [uint32]$hostB.Pid) -and
        ($statusBConflict.visible -eq $false) -and ($statusBConflict.shortcut.state -eq 'conflict') -and ($null -eq $statusBConflict.shortcut.active) -and
        (-not [string]::IsNullOrWhiteSpace([string]$statusBConflict.shortcut.reason)) -and
        ($suggestions.Count -ge 1) -and (($suggestions -notcontains [string]$statusBConflict.shortcut.requested)) -and
        (@($statusBConflict.fallbackEntries) -contains 'runba toggle') -and (@($statusBConflict.fallbackEntries) -contains 'runba rebind <快捷键>') -and
        ($statusBConflict.tray.available -eq $false) -and (-not [string]::IsNullOrWhiteSpace([string]$statusBConflict.tray.reason)) -and
        ($null -ne $aStillActive.status) -and ($aStillActive.status.shortcut.state -eq 'active') -and ($aStillActive.status.shortcut.active -eq $expectedShortcut)
    Add-Check 'hotkey_conflict_real_and_fallback_entries' $conflictOk ("B pid={0} state={1} active={2} requested={3} reason={4} suggestions=[{5}] fallback=[{6}] tray={7}({8}) A={9}/{10}" -f $(if ($null -ne $statusBConflict) { $statusBConflict.pid } else { 'null' }), $(if ($null -ne $statusBConflict) { $statusBConflict.shortcut.state } else { 'null' }), $(if ($null -ne $statusBConflict) { $statusBConflict.shortcut.active } else { 'null' }), $(if ($null -ne $statusBConflict) { $statusBConflict.shortcut.requested } else { 'null' }), $(if ($null -ne $statusBConflict) { $statusBConflict.shortcut.reason } else { 'null' }), ($suggestions -join '|'), $(if ($null -ne $statusBConflict) { @($statusBConflict.fallbackEntries) -join '|' } else { '' }), $(if ($null -ne $trayB) { $trayB.available } else { 'null' }), $(if ($null -ne $trayB) { $trayB.reason } else { '' }), $(if ($null -ne $aStillActive.status) { $aStillActive.status.shortcut.state } else { 'null' }), $(if ($null -ne $aStillActive.status) { $aStillActive.status.shortcut.active } else { 'null' }))
    Add-Check 'hotkey_conflict_preserves_requested_shortcut' ($null -ne $statusBConflict -and $statusBConflict.shortcut.requested -eq $expectedShortcut) ("启动 --shortcut={0} 发生占用冲突并等待设置初始化稳定后 status.requested={1}、reason={2}" -f $expectedShortcut, $(if ($null -ne $statusBConflict) { $statusBConflict.shortcut.requested } else { 'null' }), $(if ($null -ne $statusBConflict) { $statusBConflict.shortcut.reason } else { 'null' }))

    # 冲突期间 toggle 仍可用，并验证 B 的隔离根目录同样独立创建。
    $bToggleShow = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('toggle', '--profile', $script:ProfileB) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $bShown = $null
    if (-not $bToggleShow.timedOut -and $bToggleShow.exitCode -eq 0) { try { $bShown = $bToggleShow.stdout | ConvertFrom-Json -Depth 20 } catch { $bShown = $null } }
    $bWinShown = if ($null -ne $bShown) { Wait-MainWindowState -ProcessId $hostB.Pid -ExpectedVisible $true -TimeoutMs 4000 } else { [pscustomobject]@{ Satisfied = $false; MainWindows = @(); AllWindows = @() } }
    $bToggleHide = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('toggle', '--profile', $script:ProfileB) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $bHidden = $null
    if (-not $bToggleHide.timedOut -and $bToggleHide.exitCode -eq 0) { try { $bHidden = $bToggleHide.stdout | ConvertFrom-Json -Depth 20 } catch { $bHidden = $null } }
    $bWinHidden = if ($null -ne $bHidden) { Wait-MainWindowState -ProcessId $hostB.Pid -ExpectedVisible $false -TimeoutMs 4000 } else { [pscustomobject]@{ Satisfied = $false; MainWindows = @(); AllWindows = @() } }
    $bRootStats = Get-DirectoryStats $script:IsolatedRootB
    $dbPathB = Join-Path $script:IsolatedRootB 'runba-test\data\runba.sqlite3'
    $conflictToggleOk = (-not $bToggleShow.timedOut) -and ($bToggleShow.exitCode -eq 0) -and ($null -ne $bShown) -and ($bShown.visible -eq $true) -and ($bShown.shortcut.state -eq 'conflict') -and
        $bWinShown.Satisfied -and (-not $bToggleHide.timedOut) -and ($bToggleHide.exitCode -eq 0) -and ($null -ne $bHidden) -and ($bHidden.visible -eq $false) -and $bWinHidden.Satisfied -and
        ($bRootStats.exists -and ($bRootStats.fileCount -gt 0) -and (Test-Path -LiteralPath $dbPathB -PathType Leaf)) -and (Test-Path -LiteralPath (Join-Path $script:IsolatedRootB 'apps') -PathType Container)
    Add-Check 'conflict_toggle_and_separate_isolation' $conflictToggleOk ("B showExit={0} visible={1} mainVisibleWindows={2} state={3}；hideExit={4} visible={5} mainVisibleWindows={6}；B isolationFiles={7} dbExists={8}" -f $bToggleShow.exitCode, $(if ($null -ne $bShown) { $bShown.visible } else { 'null' }), @($bWinShown.MainWindows).Count, $(if ($null -ne $bShown) { $bShown.shortcut.state } else { 'null' }), $bToggleHide.exitCode, $(if ($null -ne $bHidden) { $bHidden.visible } else { 'null' }), @($bWinHidden.MainWindows).Count, $bRootStats.fileCount, (Test-Path -LiteralPath $dbPathB -PathType Leaf))

    # 冲突状态下改绑到仍被占用的键和系统保留键必须失败，且不改变原状态。
    $bRebindOccupied = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('rebind', $script:ShortcutA, '--profile', $script:ProfileB) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $bRebindReserved = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('rebind', 'Win+L', '--profile', $script:ProfileB) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $bStatusAfterFail = Invoke-StatusRequest -Profile $script:ProfileB
    $bFailOk = ($bRebindOccupied.exitCode -ne 0) -and ($bRebindOccupied.stderr -match '原因') -and ($bRebindReserved.exitCode -ne 0) -and
        ($null -ne $bStatusAfterFail.status) -and ($bStatusAfterFail.status.shortcut.state -eq 'conflict') -and ($null -eq $bStatusAfterFail.status.shortcut.active) -and
        ($bStatusAfterFail.status.shortcut.requested -eq $expectedShortcut) -and ($hostB.Process.HostAlive() -eq $true)
    Add-Check 'conflict_rebind_failure_keeps_state' $bFailOk ("occupiedExit={0} reservedExit={1} state={2} active={3} requested={4} stderrOccupied={5}" -f $bRebindOccupied.exitCode, $bRebindReserved.exitCode, $(if ($null -ne $bStatusAfterFail.status) { $bStatusAfterFail.status.shortcut.state } else { 'null' }), $(if ($null -ne $bStatusAfterFail.status) { $bStatusAfterFail.status.shortcut.active } else { 'null' }), $(if ($null -ne $bStatusAfterFail.status) { $bStatusAfterFail.status.shortcut.requested } else { 'null' }), $bRebindOccupied.stderr.Trim())

    # 冲突恢复：B 改绑到空闲备用键成功；A 再改绑到 B 占用的键失败并保留原键。
    $altShortcut = $script:ShortcutAlt
    $bRebindOk = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('rebind', $altShortcut, '--profile', $script:ProfileB) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $bRecovered = $null
    if (-not $bRebindOk.timedOut -and $bRebindOk.exitCode -eq 0) { try { $bRecovered = $bRebindOk.stdout | ConvertFrom-Json -Depth 20 } catch { $bRecovered = $null } }
    $aRebindOccupied = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('rebind', $altShortcut, '--profile', $script:ProfileA) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $aAfterFailed = Invoke-StatusRequest -Profile $script:ProfileA
    $aStillOld = ($null -ne $aAfterFailed.status) -and ($aAfterFailed.status.shortcut.state -eq 'active') -and ($aAfterFailed.status.shortcut.active -eq $expectedShortcut) -and ($aAfterFailed.status.shortcut.requested -eq $expectedShortcut)
    $rebindRecoveryOk = (-not $bRebindOk.timedOut) -and ($bRebindOk.exitCode -eq 0) -and ($null -ne $bRecovered) -and ($bRecovered.shortcut.state -eq 'active') -and ($bRecovered.shortcut.active -eq $altShortcut) -and
        (@($bRecovered.shortcut.suggestions).Count -eq 0) -and ($null -eq $bRecovered.shortcut.reason) -and
        ($aRebindOccupied.exitCode -ne 0) -and ($aRebindOccupied.stderr -match '原因') -and $aStillOld -and $hostA.Process.HostAlive() -and $hostB.Process.HostAlive()
    Add-Check 'rebind_transaction_recovers_conflict_and_preserves_old_key' $rebindRecoveryOk ("B recoveryExit={0} stderr={1} state={2} active={3}；A occupiedExit={4} A state={5}/{6}/{7}" -f $bRebindOk.exitCode, $bRebindOk.stderr.Trim(), $(if ($null -ne $bRecovered) { $bRecovered.shortcut.state } else { 'null' }), $(if ($null -ne $bRecovered) { $bRecovered.shortcut.active } else { 'null' }), $aRebindOccupied.exitCode, $(if ($null -ne $aAfterFailed.status) { $aAfterFailed.status.shortcut.state } else { 'null' }), $(if ($null -ne $aAfterFailed.status) { $aAfterFailed.status.shortcut.active } else { 'null' }), $(if ($null -ne $aAfterFailed.status) { $aAfterFailed.status.shortcut.requested } else { 'null' }))

    # 6. B 有序退出，释放备用键；A 改绑到备用键后再恢复原快捷键。
    $bQuit = Stop-HostGraceful -HostInfo $hostB -TimeoutSeconds 20
    $bStatusAfterQuit = Invoke-StatusRequest -Profile $script:ProfileB
    $bQuitAgain = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('quit', '--profile', $script:ProfileB) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $bCleanOk = $bQuit.quitExitCode -eq 0 -and $bQuit.hostExited -and ($bQuit.hostExitCode -eq 0) -and $bQuit.cleanMarker -and (-not $bQuit.fallbackTerminateUsed) -and
        (@($bQuit.jobPidsAfterQuit).Count -eq 0) -and $bQuit.handlesAllClosed -and
        ($bStatusAfterQuit.result.exitCode -ne 0) -and ($bQuitAgain.exitCode -eq 0) -and ($bQuitAgain.stdout -match '未运行') -and
        ($bQuit.currentDesktopAfter -eq $script:DesktopBefore)
    Add-Check 'graceful_quit_cleanup_and_idempotent_quit' $bCleanOk ("quitExit={0} hostExit={1} exitCode={2} cleanMarker={3} jobPidsAfterQuit={4} handlesClosed={5} statusAfterExit={6} quitAgain={7} stdout={8}" -f $bQuit.quitExitCode, $bQuit.hostExited, $bQuit.hostExitCode, $bQuit.cleanMarker, (@($bQuit.jobPidsAfterQuit) -join ','), $bQuit.handlesAllClosed, $bStatusAfterQuit.result.exitCode, $bQuitAgain.stdout.Trim(), $bQuit.quitStdout)

    $aRebindAlt = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('rebind', $altShortcut, '--profile', $script:ProfileA) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $aAltStatus = $null
    if (-not $aRebindAlt.timedOut -and $aRebindAlt.exitCode -eq 0) { try { $aAltStatus = $aRebindAlt.stdout | ConvertFrom-Json -Depth 20 } catch { $aAltStatus = $null } }
    $aRebindBack = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('rebind', $expectedShortcut, '--profile', $script:ProfileA) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $aBackStatus = $null
    if (-not $aRebindBack.timedOut -and $aRebindBack.exitCode -eq 0) { try { $aBackStatus = $aRebindBack.stdout | ConvertFrom-Json -Depth 20 } catch { $aBackStatus = $null } }
    $restoreShortcutOk = ($aRebindAlt.exitCode -eq 0) -and ($null -ne $aAltStatus) -and ($aAltStatus.shortcut.active -eq $altShortcut) -and ($aAltStatus.shortcut.state -eq 'active') -and
        ($aRebindBack.exitCode -eq 0) -and ($null -ne $aBackStatus) -and ($aBackStatus.shortcut.active -eq $expectedShortcut) -and ($aBackStatus.shortcut.state -eq 'active')
    Add-Check 'rebind_after_occupant_quits_and_restore' $restoreShortcutOk ("A->{0} exit={1} active={2} stderr={3}；A->{4} exit={5} active={6} stderr={7}" -f $altShortcut, $aRebindAlt.exitCode, $(if ($null -ne $aAltStatus) { $aAltStatus.shortcut.active } else { 'null' }), $aRebindAlt.stderr.Trim(), $expectedShortcut, $aRebindBack.exitCode, $(if ($null -ne $aBackStatus) { $aBackStatus.shortcut.active } else { 'null' }), $aRebindBack.stderr.Trim())

    # 7. A 有序退出：核对清理、隔离根保留、状态与 toggle 错误；重启复用同一隔离根。
    $aQuit = Stop-HostGraceful -HostInfo $hostA -TimeoutSeconds 20
    $rootStatsAfterAQuit = Get-DirectoryStats $script:IsolatedRootA
    $aAfterQuit = Invoke-StatusRequest -Profile $script:ProfileA
    $aToggleAfterQuit = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('toggle', '--profile', $script:ProfileA) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
    $aQuitOk = $aQuit.quitExitCode -eq 0 -and $aQuit.hostExited -and ($aQuit.hostExitCode -eq 0) -and $aQuit.cleanMarker -and (-not $aQuit.fallbackTerminateUsed) -and
        (@($aQuit.jobPidsAfterQuit).Count -eq 0) -and $aQuit.handlesAllClosed -and
        ($rootStatsAfterAQuit.exists -and ($rootStatsAfterAQuit.fileCount -gt 0) -and (Test-Path -LiteralPath $dbPathA -PathType Leaf)) -and
        ($aAfterQuit.result.exitCode -ne 0) -and ($aToggleAfterQuit.exitCode -ne 0) -and ($aToggleAfterQuit.stderr -match '没有找到运行中的 Runba 实例') -and
        ($aQuit.currentDesktopAfter -eq $script:DesktopBefore)
    Add-Check 'graceful_quit_cleanup_and_persisted_isolation' $aQuitOk ("quitExit={0} hostExit={1} exitCode={2} cleanMarker={3} jobPids={4} handlesClosed={5} isolationFiles={6}->{7} statusAfterExit={8} toggleAfterExit={9}" -f $aQuit.quitExitCode, $aQuit.hostExited, $aQuit.hostExitCode, $aQuit.cleanMarker, (@($aQuit.jobPidsAfterQuit) -join ','), $aQuit.handlesAllClosed, $rootStats1.fileCount, $rootStatsAfterAQuit.fileCount, $aAfterQuit.result.exitCode, $aToggleAfterQuit.exitCode)

    # 重启同 profile/同快捷键/同隔离根，验证互斥量、管道、热键、窗口已释放且数据保留。
    $hostA2 = Start-HostOnPrivateDesktop -Label 'host-a-restart' -Profile $script:ProfileA -Shortcut $expectedShortcut -IsolatedRoot $script:IsolatedRootA -Hidden $true
    $statusA2 = Wait-HostReady -HostInfo $hostA2 -TimeoutSeconds 30
    $rootStatsA2 = Get-DirectoryStats $script:IsolatedRootA
    $restartOk = ($null -ne $statusA2) -and ($statusA2.running -eq $true) -and ([uint32]$statusA2.pid -eq [uint32]$hostA2.Pid) -and ($statusA2.visible -eq $false) -and
        ($statusA2.shortcut.state -eq 'active') -and ($statusA2.shortcut.active -eq $expectedShortcut) -and
        $rootStatsA2.exists -and (Test-Path -LiteralPath $dbPathA -PathType Leaf) -and ($rootStatsA2.fileCount -gt 0)
    Add-Check 'restart_after_graceful_quit_reclaims_resources' $restartOk ("newPid={0} oldPid={1} state={2}/{3} visible={4} isolationFiles={5} dbExists={6}" -f $hostA2.Pid, $hostA.Pid, $(if ($null -ne $statusA2) { $statusA2.shortcut.state } else { 'null' }), $(if ($null -ne $statusA2) { $statusA2.shortcut.active } else { 'null' }), $(if ($null -ne $statusA2) { $statusA2.visible } else { 'null' }), $rootStatsA2.fileCount, (Test-Path -LiteralPath $dbPathA -PathType Leaf))

    # 8. 异常终止后恢复：只强杀本次 Job，系统应回收互斥量/管道/热键，下一实例可同 profile 启动。
    $forceA = Stop-HostForce -HostInfo $hostA2
    $hostA3 = Start-HostOnPrivateDesktop -Label 'host-a-after-crash' -Profile $script:ProfileA -Shortcut $expectedShortcut -IsolatedRoot $script:IsolatedRootA -Hidden $true
    $statusA3 = Wait-HostReady -HostInfo $hostA3 -TimeoutSeconds 30
    $crashRecoveryOk = $forceA.terminateOk -and $forceA.hostExited -and $forceA.handlesAllClosed -and
        ($null -ne $statusA3) -and ($statusA3.running -eq $true) -and ([uint32]$statusA3.pid -eq [uint32]$hostA3.Pid) -and
        ($statusA3.shortcut.state -eq 'active') -and ($statusA3.shortcut.active -eq $expectedShortcut) -and ($statusA3.visible -eq $false)
    Add-Check 'restart_after_abnormal_termination_recovers' $crashRecoveryOk ("forcedExitCode={0} jobPidsAfterTerminate={1} newPid={2} state={3}/{4} profile={5}" -f $forceA.hostExitCode, (@($forceA.jobPidsAfterTerminate) -join ','), $(if ($null -ne $statusA3) { $statusA3.pid } else { 'null' }), $(if ($null -ne $statusA3) { $statusA3.shortcut.state } else { 'null' }), $(if ($null -ne $statusA3) { $statusA3.shortcut.active } else { 'null' }), $(if ($null -ne $statusA3) { $statusA3.profile } else { 'null' }))

    if ($null -ne $statusA3) {
        $a3Quit = Stop-HostGraceful -HostInfo $hostA3 -TimeoutSeconds 20
        Add-Check 'final_session_graceful_quit' (($a3Quit.quitExitCode -eq 0) -and $a3Quit.hostExited -and ($a3Quit.hostExitCode -eq 0) -and $a3Quit.cleanMarker -and (-not $a3Quit.fallbackTerminateUsed) -and (@($a3Quit.jobPidsAfterQuit).Count -eq 0) -and $a3Quit.handlesAllClosed) ("exitCode={0} cleanMarker={1} jobPids={2} stdout={3}" -f $a3Quit.hostExitCode, $a3Quit.cleanMarker, (@($a3Quit.jobPidsAfterQuit) -join ','), $a3Quit.quitStdout)
    }
} catch {
    if ($_.Exception -isnot [System.OperationCanceledException]) {
        Add-Check 'unhandled_acceptance_error' $false $_.Exception.Message
        Write-Host $_.ScriptStackTrace -ForegroundColor DarkGray
    }
} finally {
    # 最终清理：任何未关闭宿主先 quit 再 Job 兜底，关闭私有桌面并删除隔离根。
    $cleanupHosts = @()
    foreach ($info in $script:Hosts) {
        if (-not $info.Closed) {
            $stop = if ($info.Process.HostAlive()) { Stop-HostGraceful -HostInfo $info -TimeoutSeconds 15 } else { Stop-HostForce -HostInfo $info }
            $cleanupHosts += [ordered]@{ label = $info.Label; closed = $info.Closed; kind = $info.CloseKind; result = $stop }
        } else {
            $cleanupHosts += [ordered]@{ label = $info.Label; closed = $true; kind = $info.CloseKind; result = $null }
        }
    }
    $desktopClosed = $true
    if ($null -ne $script:Desktop) { $desktopClosed = $script:Desktop.Close() }
    $roots = @()
    foreach ($pair in @(@{ label = 'A'; path = $script:IsolatedRootA }, @{ label = 'B'; path = $script:IsolatedRootB }, @{ label = 'guard'; path = $script:IsolatedRootGuard })) {
        if ($pair.path -eq '') { continue }
        $stats = Get-DirectoryStats $pair.path
        $removed = Remove-DirectoryStrict $pair.path
        $roots += [ordered]@{ label = $pair.label; path = $pair.path; stats = $stats; removed = $removed; remains = (Test-Path -LiteralPath $pair.path) }
    }
    $pinnedRunbaAfter = if ($script:PinnedRunba -and (Test-Path -LiteralPath $script:PinnedRunba)) { Get-Sha256Hex $script:PinnedRunba } else { $null }
    $pinnedWorkerAfter = if ($script:PinnedWorker -and (Test-Path -LiteralPath $script:PinnedWorker)) { Get-Sha256Hex $script:PinnedWorker } else { $null }
    $pinnedUnchanged = ($null -ne $script:RumbaInfo) -and ($null -ne $script:WorkerInfo) -and
        ($pinnedRunbaAfter -eq $script:RumbaInfo.pinnedSha256Before) -and ($pinnedWorkerAfter -eq $script:WorkerInfo.pinnedSha256Before)
    if ($null -ne $script:RumbaInfo) { $script:RumbaInfo.pinnedSha256After = $pinnedRunbaAfter; $script:RumbaInfo.pinnedHashUnchanged = ($pinnedRunbaAfter -eq $script:RumbaInfo.pinnedSha256Before) }
    if ($null -ne $script:WorkerInfo) { $script:WorkerInfo.pinnedSha256After = $pinnedWorkerAfter; $script:WorkerInfo.pinnedHashUnchanged = ($pinnedWorkerAfter -eq $script:WorkerInfo.pinnedSha256Before) }
    $desktopAfter = if ($script:DesktopBefore -ne '') { [RunbaP23.Native]::GetCurrentDesktopName() } else { '' }
    $rootRemovalOk = @($roots | Where-Object { -not $_.removed -or $_.remains }).Count -eq 0
    $uncleanHosts = @($cleanupHosts | Where-Object { $_.result -and (($_.result.fallbackTerminateUsed -eq $true) -or ($_.result.hostExitCode -ne 0)) -and $_.kind -ne 'forced-terminate' })
    $script:FinalCleanup = [ordered]@{
        hosts = $cleanupHosts
        desktopClosed = $desktopClosed
        isolatedRoots = $roots
        isolatedRootsRemoved = $rootRemovalOk
        pinnedRunbaSha256Before = if ($null -ne $script:RumbaInfo) { $script:RumbaInfo.pinnedSha256Before } else { $null }
        pinnedRunbaSha256After = $pinnedRunbaAfter
        pinnedWorkerSha256Before = if ($null -ne $script:WorkerInfo) { $script:WorkerInfo.pinnedSha256Before } else { $null }
        pinnedWorkerSha256After = $pinnedWorkerAfter
        pinnedHashesUnchanged = $pinnedUnchanged
        currentDesktopBefore = $script:DesktopBefore
        currentDesktopAfter = $desktopAfter
        currentDesktopUnchanged = ($desktopAfter -eq $script:DesktopBefore)
        runDirectory = $script:RunDir
        reportPath = $script:ReportPath
    }
    $cleanupOk = ($null -eq $script:Desktop -or $desktopClosed) -and $rootRemovalOk -and $pinnedUnchanged -and ($desktopAfter -eq $script:DesktopBefore) -and
        (@($cleanupHosts | Where-Object { (-not $_.closed) -or ($_.kind -eq 'fallback-terminate') }).Count -eq 0)
    $hostSummary = (@($cleanupHosts | ForEach-Object { "$($_.label):$($_.kind)" }) -join ',')
    Add-Check 'final_cleanup_desktop_isolation_and_hashes' $cleanupOk ("desktopClosed={0} rootsRemoved={1} pinnedHashesUnchanged={2} currentDesktop={3}->{4} hosts={5}" -f $desktopClosed, $rootRemovalOk, $pinnedUnchanged, $script:DesktopBefore, $desktopAfter, $hostSummary)

    $finishedUtc = Get-UtcNowText
    $allPass = ($script:Checks.Count -gt 0) -and (@($script:Checks | Where-Object { $_.pass -ne $true }).Count -eq 0)
    $failedChecks = @($script:Checks | Where-Object { $_.pass -ne $true } | ForEach-Object { $_.name })
    $reportObject = [ordered]@{
        schemaVersion = 1
        kind = 'runba-windows-p23-acceptance'
        task = 'P23w'
        verdict = if ($allPass) { 'pass' } else { 'fail' }
        pass = $allPass
        startedUtc = $script:StartedUtc
        finishedUtc = $finishedUtc
        elapsedSeconds = [Math]::Round(((Get-MonotonicSeconds) - $startedMonotonic), 3)
        profileA = $script:ProfileA
        profileB = $script:ProfileB
        profileGuard = $script:ProfileGuard
        shortcuts = [ordered]@{ initial = $script:ShortcutA; alternate = $script:ShortcutAlt; guard = $script:ShortcutGuard }
        privateDesktop = $script:DesktopName
        isolatedRoots = [ordered]@{ A = $script:IsolatedRootA; B = $script:IsolatedRootB; guard = $script:IsolatedRootGuard }
        runDirectory = $script:RunDir
        environment = $script:Environment
        binaries = [ordered]@{
            runba = $script:RumbaInfo
            worker = $script:WorkerInfo
            pluginHost = $pluginHostInfo
            p22CandidateDocumented = [ordered]@{ runbaSha256 = $p22RunbaHash; workerSha256 = $p22WorkerHash; runbaMatches = ($null -ne $script:RumbaInfo -and $script:RumbaInfo.sourceSha256 -eq $p22RunbaHash); workerMatches = ($null -ne $script:WorkerInfo -and $script:WorkerInfo.sourceSha256 -eq $p22WorkerHash) }
        }
        reusedEvidence = $script:ReusedEvidence
        guardStatus = $script:GuardStatus
        checks = $script:Checks
        failedChecks = $failedChecks
        anomalies = $script:Anomalies
        cleanup = $script:FinalCleanup
        limitations = @(
            '私有桌面没有 Explorer 通知区域：tray.available=false 及失败原因已实测，真实托盘图标/点击/气泡/多显示器托盘未在本轮验证。',
            '私有桌面前台窗口为空：焦点记录为未尝试并保留原因，真实桌面跨应用焦点捕获/恢复与真实热键按键触发未操作。',
            '未发送真实键盘/IME 输入：真实微软拼音、候选窗与中文提交只完成既有 P09/P17/P21 证据复用，实机方法见 docs/P23-windows.md。',
            '本轮为 Windows x64 真机；ARM64 安装包/原生运行未验证，实机检查方法见 docs/P23-windows.md。',
            '本轮不安装插件：真实六包窗口行为复用 P18w 原始清单与包摘要；同版本 worker 已固定副本、哈希与 RUNBA_SCRIPT_WORKER 环境注入，但新 profile 未触发插件工作进程。',
            '未访问真实剪贴板、正式数据目录、系统跟踪或用户当前桌面；未测睡眠唤醒、锁屏、系统缩放变化和第三方应用粘贴。'
        )
        safety = [ordered]@{
            noBuildInvoked = $true
            targetSoakTouched = $false
            currentDesktopUnchanged = ($desktopAfter -eq $script:DesktopBefore)
            noSwitchDesktopOrSetThreadDesktop = $true
            noInputInjection = $true
            noRealClipboardAccess = $true
            noFormalDataAccess = $true
            noSystemWideTracing = $true
            noElevation = $true
            clientCommandsRunWithoutWindow = $true
            privateDesktopOnly = $true
            windowEnumerationScope = '仅 CreateDesktopW 创建的私有桌面句柄与本次启动 PID'
            processTrackingScope = '仅本次 CreateProcessW 创建并加入独立 Job Object 的进程树'
        }
        eventsPath = Join-Path $script:RunDir 'events.ndjson'
    }
    if ($script:ReportPath -ne '') {
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $script:ReportPath) | Out-Null
        Write-JsonFile -Path $script:ReportPath -Value $reportObject
    }
    Write-Host ("P23w 结果：verdict={0} checks={1}/{2} report={3}" -f $reportObject.verdict, (@($script:Checks | Where-Object { $_.pass -eq $true }).Count), $script:Checks.Count, $script:ReportPath)
    if ($failedChecks.Count -gt 0) { Write-Host ("未通过项：{0}" -f ($failedChecks -join ', ')) -ForegroundColor Red }
    if ($script:Events) { $script:Events.Dispose() }

    # 默认清理临时副本与日志（保留报告文件）；-KeepTemp 或报告位于运行目录时保留供复核。
    $reportInsideRunDir = ($script:ReportPath -ne '') -and $script:ReportPath.StartsWith($script:RunDir, [System.StringComparison]::OrdinalIgnoreCase)
    if (-not $KeepTemp -and -not $reportInsideRunDir -and $script:RunDir -ne '' -and (Test-Path -LiteralPath $script:RunDir)) {
        $script:RunDirRemoved = Remove-DirectoryStrict $script:RunDir
    }
    $exitCode = if ($allPass) { 0 } else { 1 }
}
exit $exitCode
