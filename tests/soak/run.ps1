# @author kongweiguang
#requires -Version 7.0
<#
轻量可复跑的 Windows 24 小时真实常驻验收脚本（P22s）。
在私有桌面 + Job Object 内启动固定复制的 Release runba 与 worker，使用唯一临时 profile
和 target/soak 下的隔离根，不截屏、不切换桌面、不触发热键、不启用剪贴板、不读取真实用户数据。
短测必须显式传 -AllowShortRun，且报告中的 pass 只在完整 24 小时且全部完整性检查通过时为 true。
#>

param(
    [int]$DurationSeconds = 86400,
    [int]$SampleIntervalSeconds = 60,
    [int]$WarmupSeconds = 60,
    [int]$StartupTimeoutSeconds = 30,
    [int]$QuitTimeoutSeconds = 20,
    [string]$RepoRoot = '',
    [string]$RunbaBin = '',
    [string]$WorkerBin = '',
    [string]$ProfileName = '',
    [string]$Shortcut = 'Ctrl+Alt+Shift+F12',
    [switch]$AllowShortRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# 常量集中定义，避免主流程与报告在多次采样间对超时、路径和目标值产生分歧。
$script:RequiredSoakSeconds = 86400
$script:TargetCpuIdlePercent = 0.2
$script:TargetPrivateMemoryMiB = 50.0
$script:CsvHeader = @(
    'sampleIndex', 'utc', 'elapsedSeconds', 'hostAlive', 'statusOk', 'statusLatencyMs',
    'hostPid', 'jobActiveProcesses', 'jobProcessCount', 'workerCount', 'workerPids', 'helperCount',
    'helperPids', 'visible', 'shortcutState',
    'trayAvailable', 'hostCpuSeconds', 'jobCpuSeconds', 'cpuRawPercent', 'cpuNormalizedPercent',
    'hostPrivateMiB', 'hostWorkingSetMiB', 'workerPrivateMiB', 'workerWorkingSetMiB',
    'helperPrivateMiB', 'helperWorkingSetMiB',
    'combinedPrivateMiB', 'combinedWorkingSetMiB', 'hostHandles', 'workerHandles', 'helperHandles',
    'hostIoReadBytes', 'hostIoWriteBytes', 'hostIoOtherBytes',
    'workerIoReadBytes', 'workerIoWriteBytes', 'workerIoOtherBytes'
)

# 内嵌 Win32 辅助类：只使用 PowerShell 7 自带 Roslyn 在内存编译，不触发 Cargo 构建；
# Job Object 与进程句柄确保只枚举、采样和清理本次脚本创建的进程树。
$script:NativeSource = @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace RunbaSoak
{
    /// <summary>
    /// 仅承载 P/Invoke 与结构体布局，保持所有 Win32 调用集中在一个可审计位置。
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
        internal const int JobObjectBasicAccountingInformation = 1;
        internal const int JobObjectBasicProcessIdList = 3;
        internal const int JobObjectExtendedLimitInformation = 9;
        internal const uint PROCESS_QUERY_INFORMATION = 0x0400;
        internal const uint PROCESS_QUERY_LIMITED_INFORMATION = 0x1000;
        internal const uint PROCESS_VM_READ = 0x0010;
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
        internal struct JOBOBJECT_BASIC_ACCOUNTING_INFORMATION
        {
            public long TotalUserTime;
            public long TotalKernelTime;
            public long ThisPeriodTotalUserTime;
            public long ThisPeriodTotalKernelTime;
            public uint TotalPageFaultCount;
            public uint TotalProcesses;
            public uint ActiveProcesses;
            public uint TotalTerminatedProcesses;
        }

        [StructLayout(LayoutKind.Sequential)]
        internal struct FILETIME
        {
            public uint dwLowDateTime;
            public uint dwHighDateTime;
        }

        [StructLayout(LayoutKind.Sequential)]
        internal struct PROCESS_MEMORY_COUNTERS
        {
            public uint cb;
            public uint PageFaultCount;
            public UIntPtr PeakWorkingSetSize;
            public UIntPtr WorkingSetSize;
            public UIntPtr QuotaPeakPagedPoolUsage;
            public UIntPtr QuotaPagedPoolUsage;
            public UIntPtr QuotaPeakNonPagedPoolUsage;
            public UIntPtr QuotaNonPagedPoolUsage;
            public UIntPtr PagefileUsage;
            public UIntPtr PeakPagefileUsage;
            public UIntPtr PrivateUsage;
        }

        [StructLayout(LayoutKind.Sequential)]
        internal struct MEMORYSTATUSEX
        {
            public uint dwLength;
            public uint dwMemoryLoad;
            public ulong ullTotalPhys;
            public ulong ullAvailPhys;
            public ulong ullTotalPageFile;
            public ulong ullAvailPageFile;
            public ulong ullTotalVirtual;
            public ulong ullAvailVirtual;
            public ulong ullAvailExtendedVirtual;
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

        [DllImport("kernel32.dll")]
        internal static extern IntPtr GetCurrentProcess();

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

        [DllImport("kernel32.dll", EntryPoint = "QueryInformationJobObject", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool QueryJobAccounting(
            IntPtr hJob, int infoClass, out JOBOBJECT_BASIC_ACCOUNTING_INFORMATION info,
            uint length, out uint returnLength);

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
        internal static extern IntPtr OpenProcess(
            uint dwDesiredAccess, [MarshalAs(UnmanagedType.Bool)] bool bInheritHandle, uint dwProcessId);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool GetProcessTimes(
            IntPtr hProcess, out FILETIME creationTime, out FILETIME exitTime,
            out FILETIME kernelTime, out FILETIME userTime);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool GetProcessHandleCount(IntPtr hProcess, out uint handleCount);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool GetProcessIoCounters(IntPtr hProcess, out IO_COUNTERS counters);

        [DllImport("psapi.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool GetProcessMemoryInfo(
            IntPtr hProcess, out PROCESS_MEMORY_COUNTERS counters, uint cb);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool QueryFullProcessImageNameW(
            IntPtr hProcess, uint dwFlags, StringBuilder lpExeName, ref uint lpdwSize);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool GlobalMemoryStatusEx(ref MEMORYSTATUSEX lpBuffer);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool SetConsoleCtrlHandler(ConsoleCtrlDelegate handler, bool add);

        internal delegate bool ConsoleCtrlDelegate(uint ctrlType);
    }

    /// <summary>
    /// 单个受监控进程的即时资源快照；只来自本 Job Object 或本次创建的宿主句柄。
    /// </summary>
    public sealed class ProcessStats
    {
        public uint Pid;
        public bool IsHost;
        public bool QueryOk;
        public string ExecutablePath = "";
        public double UserSeconds;
        public double KernelSeconds;
        public double TotalCpuSeconds;
        public ulong PrivateBytes;
        public ulong WorkingSetBytes;
        public ulong PeakWorkingSetBytes;
        public uint HandleCount;
        public ulong IoReadBytes;
        public ulong IoWriteBytes;
        public ulong IoOtherBytes;
    }

    /// <summary>
    /// 一次 Job 采样结果：包含 Job 记账累计值、活动进程和宿主存活状态。
    /// </summary>
    public sealed class HostSnapshot
    {
        public uint[] ProcessIds = new uint[0];
        public ProcessStats[] Processes = new ProcessStats[0];
        public long JobTotalUserTime100ns;
        public long JobTotalKernelTime100ns;
        public uint JobActiveProcesses;
        public uint JobRunningProcesses;
        public uint JobTotalProcesses;
        public uint JobTotalTerminatedProcesses;
        public uint JobTotalPageFaultCount;
        public ulong JobPeakJobMemoryUsed;
        public ulong JobPeakProcessMemoryUsed;
        public bool HostAlive;
        public uint HostExitCode;
    }

    /// <summary>
    /// 有界等待宿主退出的结果，区分超时与真实退出码。
    /// </summary>
    public sealed class ExitWaitResult
    {
        public bool Exited;
        public uint ExitCode;
    }

    /// <summary>
    /// 关闭本次运行持有句柄的结果；逐一记录便于报告定位清理失败点。
    /// </summary>
    public sealed class CloseResult
    {
        public bool ProcessHandleClosed;
        public bool JobHandleClosed;
        public bool DesktopClosed;
        public bool AllClosed;
    }

    /// <summary>
    /// Win32 有状态封装：只持有本次创建的私有桌面、Job、宿主进程与 PID。
    /// 任何采样都只查询该 Job 或该进程句柄，不扫描系统进程表。
    /// </summary>
    public sealed class SoakHost
    {
        private IntPtr _desktop;
        private IntPtr _job;
        private IntPtr _process;
        private uint _pid;
        private string _desktopName;
        private bool _closed;
        private CloseResult _closeResult;

        internal SoakHost(IntPtr desktop, IntPtr job, IntPtr process, uint pid, string desktopName)
        {
            _desktop = desktop;
            _job = job;
            _process = process;
            _pid = pid;
            _desktopName = desktopName;
        }

        /// <summary>本次创建的宿主 PID，用于校验 status 返回的 pid 防止连到其他实例。</summary>
        public uint HostPid { get { return _pid; } }

        /// <summary>本次创建的私有桌面名，仅作证据记录，不用于切换当前桌面。</summary>
        public string DesktopName { get { return _desktopName; } }

        /// <summary>只通过自己的进程句柄判断存活，不查询其他进程。</summary>
        public bool HostAlive()
        {
            if (_closed || _process == IntPtr.Zero) return false;
            return NativeMethods.WaitForSingleObject(_process, 0) == NativeMethods.WAIT_TIMEOUT;
        }

        /// <summary>有界等待自己的宿主退出；超时不抛出，交由调用方决定回退终止。</summary>
        public ExitWaitResult WaitForExit(int timeoutMs)
        {
            ExitWaitResult result = new ExitWaitResult();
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

        /// <summary>
        /// 读取本 Job 的活动 PID 列表；先查进程列表再查内存/CPU，避免把系统其他进程算入趋势。
        /// </summary>
        private uint[] QueryJobPids()
        {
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
            throw new Exception("Job 活动进程数量超过本次采样上限");
        }

        /// <summary>
        /// 读取 Job 记账累计时间与峰值；即使未来运行中出现短生命周期 worker，也能保留累计 CPU。
        /// </summary>
        private NativeMethods.JOBOBJECT_BASIC_ACCOUNTING_INFORMATION QueryAccounting()
        {
            NativeMethods.JOBOBJECT_BASIC_ACCOUNTING_INFORMATION accounting;
            uint returned = 0;
            uint size = (uint)Marshal.SizeOf(typeof(NativeMethods.JOBOBJECT_BASIC_ACCOUNTING_INFORMATION));
            bool ok = NativeMethods.QueryJobAccounting(
                _job, NativeMethods.JobObjectBasicAccountingInformation, out accounting, size, out returned);
            if (!ok)
            {
                int error = Marshal.GetLastWin32Error();
                throw new Exception("QueryInformationJobObject(记账) 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
            }
            return accounting;
        }

        /// <summary>
        /// 对单个本 Job 进程读取 CPU、内存、句柄与 IO；进程在列表与读取间退出时返回 QueryOk=false。
        /// </summary>
        private static ProcessStats ReadStats(IntPtr handle, uint pid, bool isHost)
        {
            ProcessStats stats = new ProcessStats();
            stats.Pid = pid;
            stats.IsHost = isHost;
            NativeMethods.FILETIME creation, exit, kernel, user;
            bool hasTimes = NativeMethods.GetProcessTimes(handle, out creation, out exit, out kernel, out user);
            if (hasTimes)
            {
                double userSeconds = (((ulong)user.dwHighDateTime << 32) | user.dwLowDateTime) / 10000000.0;
                double kernelSeconds = (((ulong)kernel.dwHighDateTime << 32) | kernel.dwLowDateTime) / 10000000.0;
                stats.UserSeconds = userSeconds;
                stats.KernelSeconds = kernelSeconds;
                stats.TotalCpuSeconds = userSeconds + kernelSeconds;
            }
            NativeMethods.PROCESS_MEMORY_COUNTERS memory;
            uint memorySize = (uint)Marshal.SizeOf(typeof(NativeMethods.PROCESS_MEMORY_COUNTERS));
            if (NativeMethods.GetProcessMemoryInfo(handle, out memory, memorySize))
            {
                stats.WorkingSetBytes = (ulong)memory.WorkingSetSize.ToUInt64();
                stats.PeakWorkingSetBytes = (ulong)memory.PeakWorkingSetSize.ToUInt64();
                stats.PrivateBytes = (ulong)memory.PrivateUsage.ToUInt64();
            }
            uint handles;
            if (NativeMethods.GetProcessHandleCount(handle, out handles))
            {
                stats.HandleCount = handles;
            }
            NativeMethods.IO_COUNTERS io;
            if (NativeMethods.GetProcessIoCounters(handle, out io))
            {
                stats.IoReadBytes = io.ReadTransferCount;
                stats.IoWriteBytes = io.WriteTransferCount;
                stats.IoOtherBytes = io.OtherTransferCount;
            }
            StringBuilder image = new StringBuilder(1024);
            uint imageLength = (uint)image.Capacity;
            if (NativeMethods.QueryFullProcessImageNameW(handle, 0, image, ref imageLength))
            {
                stats.ExecutablePath = image.ToString();
            }
            stats.QueryOk = hasTimes;
            return stats;
        }

        /// <summary>
        /// 采样本 Job：只枚举分配给本次宿主的进程，宿主自身永远包含在返回列表中。
        /// </summary>
        public HostSnapshot Sample()
        {
            HostSnapshot snapshot = new HostSnapshot();
            var accounting = QueryAccounting();
            snapshot.JobTotalUserTime100ns = accounting.TotalUserTime;
            snapshot.JobTotalKernelTime100ns = accounting.TotalKernelTime;
            snapshot.JobActiveProcesses = accounting.ActiveProcesses;
            snapshot.JobTotalProcesses = accounting.TotalProcesses;
            snapshot.JobTotalTerminatedProcesses = accounting.TotalTerminatedProcesses;
            snapshot.JobTotalPageFaultCount = accounting.TotalPageFaultCount;
            snapshot.JobRunningProcesses = accounting.ActiveProcesses;

            bool alive = HostAlive();
            snapshot.HostAlive = alive;
            if (!alive)
            {
                uint code = 0;
                if (_process != IntPtr.Zero && NativeMethods.GetExitCodeProcess(_process, out code))
                {
                    snapshot.HostExitCode = code;
                }
            }

            uint[] pids = QueryJobPids();
            snapshot.ProcessIds = pids;
            List<ProcessStats> list = new List<ProcessStats>();
            bool hostSeen = false;
            foreach (uint pid in pids)
            {
                bool isHost = pid == _pid;
                IntPtr handle = IntPtr.Zero;
                bool openedTemporary = false;
                if (isHost)
                {
                    handle = _process;
                }
                else
                {
                    handle = NativeMethods.OpenProcess(
                        NativeMethods.PROCESS_QUERY_LIMITED_INFORMATION |
                        NativeMethods.PROCESS_QUERY_INFORMATION |
                        NativeMethods.PROCESS_VM_READ,
                        false, pid);
                    openedTemporary = handle != IntPtr.Zero;
                }
                if (handle == IntPtr.Zero)
                {
                    ProcessStats missing = new ProcessStats();
                    missing.Pid = pid;
                    missing.IsHost = isHost;
                    missing.QueryOk = false;
                    list.Add(missing);
                    if (isHost) hostSeen = true;
                    continue;
                }
                ProcessStats stats = ReadStats(handle, pid, isHost);
                if (openedTemporary) NativeMethods.CloseHandle(handle);
                list.Add(stats);
                if (isHost) hostSeen = true;
            }
            // 极端情况下 Job 枚举可能短暂看不到刚加入的宿主，仍用自有句柄补一条保证趋势完整。
            if (!hostSeen && alive && _process != IntPtr.Zero)
            {
                list.Add(ReadStats(_process, _pid, true));
            }
            snapshot.Processes = list.ToArray();
            return snapshot;
        }

        /// <summary>
        /// 清理失败或中断时的兜底：终止本 Job 所有自有进程并等待宿主结束，不使用系统范围终止。
        /// </summary>
        public bool TerminateJob(uint exitCode)
        {
            if (_closed || _job == IntPtr.Zero) return true;
            bool ok = NativeMethods.TerminateJobObject(_job, exitCode);
            if (_process != IntPtr.Zero)
            {
                NativeMethods.WaitForSingleObject(_process, 5000);
            }
            return ok;
        }

        /// <summary>
        /// 关闭进程、Job、私有桌面句柄；幂等以便 finally 多次调用，Job 的
        /// KILL_ON_JOB_CLOSE 是脚本异常终止时防止残留子进程的最后一道保护。
        /// </summary>
        public CloseResult CloseResources()
        {
            if (_closed)
            {
                return _closeResult;
            }
            _closed = true;
            CloseResult result = new CloseResult();
            if (_process != IntPtr.Zero)
            {
                result.ProcessHandleClosed = NativeMethods.CloseHandle(_process);
                _process = IntPtr.Zero;
            }
            else
            {
                result.ProcessHandleClosed = true;
            }
            if (_job != IntPtr.Zero)
            {
                result.JobHandleClosed = NativeMethods.CloseHandle(_job);
                _job = IntPtr.Zero;
            }
            else
            {
                result.JobHandleClosed = true;
            }
            if (_desktop != IntPtr.Zero)
            {
                result.DesktopClosed = NativeMethods.CloseDesktop(_desktop);
                _desktop = IntPtr.Zero;
            }
            else
            {
                result.DesktopClosed = true;
            }
            result.AllClosed = result.ProcessHandleClosed && result.JobHandleClosed && result.DesktopClosed;
            _closeResult = result;
            return result;
        }
    }

    /// <summary>
    /// 无状态 Win32 入口；所有有状态资源都封装在 SoakHost 中，便于统一清理。
    /// </summary>
    public static class Native
    {
        private static volatile bool s_interruptRequested;
        private static readonly NativeMethods.ConsoleCtrlDelegate s_ctrlHandler = OnConsoleCtrl;
        private static bool s_handlerInstalled;

        /// <summary>
        /// 安装控制台 Ctrl+C/Ctrl+Break 拦截器，让脚本完成退出清理并写出 interrupted 报告，
        /// 而不是暴死留下缺少结论的文件；不拦截关闭窗口事件，让系统尽力回收 Job。
        /// </summary>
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

        /// <summary>控制台中断回调只置位；真正清理由脚本主循环在安全点执行。</summary>
        private static bool OnConsoleCtrl(uint ctrlType)
        {
            if (ctrlType == 0 || ctrlType == 1)
            {
                s_interruptRequested = true;
                return true;
            }
            return false;
        }

        /// <summary>供 PowerShell 在采样与休眠循环检查是否收到中断。</summary>
        public static bool InterruptRequested { get { return s_interruptRequested; } }

        /// <summary>读取当前线程桌面名称，用于前后对比证明未切换当前用户桌面。</summary>
        public static string GetCurrentDesktopName()
        {
            IntPtr desktop = NativeMethods.GetThreadDesktop(NativeMethods.GetCurrentThreadId());
            return GetUserObjectName(desktop, "当前线程桌面");
        }

        /// <summary>读取当前窗口站名称，只作为环境证据。</summary>
        public static string GetCurrentWindowStationName()
        {
            IntPtr station = NativeMethods.GetProcessWindowStation();
            return GetUserObjectName(station, "当前窗口站");
        }

        /// <summary>读取 USEROBJECT 名称的通用实现，供桌面与窗口站共用并统一错误处理。</summary>
        private static string GetUserObjectName(IntPtr handle, string label)
        {
            if (handle == IntPtr.Zero)
            {
                throw new Exception("无法获取" + label + "句柄");
            }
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

        /// <summary>读取物理内存总量，作为环境记录而非真实用户数据。</summary>
        public static ulong GetPhysicalMemoryBytes()
        {
            NativeMethods.MEMORYSTATUSEX status = new NativeMethods.MEMORYSTATUSEX();
            status.dwLength = (uint)Marshal.SizeOf(typeof(NativeMethods.MEMORYSTATUSEX));
            if (!NativeMethods.GlobalMemoryStatusEx(ref status))
            {
                int error = Marshal.GetLastWin32Error();
                throw new Exception("GlobalMemoryStatusEx 失败（Win32 " + error + "）");
            }
            return status.ullTotalPhys;
        }

        /// <summary>按 Windows 命令行规则引用单个参数，直接调用 CreateProcessW 时不依赖 shell。</summary>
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
        /// 创建私有桌面和 Job，暂停创建宿主后先加入 Job 再恢复，确保 worker 从第一刻
        /// 就在可控 Job 内；输出重定向到本次运行目录，避免管道阻塞且不触碰用户桌面。
        /// </summary>
        public static SoakHost LaunchOnPrivateDesktop(
            string desktopName, string exePath, string[] arguments, string workingDirectory,
            string stdoutPath, string stderrPath)
        {
            IntPtr desktop = IntPtr.Zero;
            IntPtr job = IntPtr.Zero;
            IntPtr process = IntPtr.Zero;
            IntPtr thread = IntPtr.Zero;
            IntPtr stdinHandle = IntPtr.Zero;
            IntPtr stdoutHandle = IntPtr.Zero;
            IntPtr stderrHandle = IntPtr.Zero;
            IntPtr desktopNamePtr = IntPtr.Zero;
            try
            {
                desktop = NativeMethods.CreateDesktopW(
                    desktopName, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero);
                if (desktop == IntPtr.Zero)
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("CreateDesktopW 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
                }
                string actualName = GetUserObjectName(desktop, "私有桌面");
                if (actualName != desktopName)
                {
                    throw new Exception("私有桌面名称不一致：期望 " + desktopName + "，实际 " + actualName);
                }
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
                SoakHost host = new SoakHost(desktop, job, process, info.dwProcessId, desktopName);
                desktop = IntPtr.Zero;
                job = IntPtr.Zero;
                process = IntPtr.Zero;
                return host;
            }
            catch
            {
                if (process != IntPtr.Zero)
                {
                    // 尚未成功加入 Job 的挂起进程不会被 TerminateJobObject 回收，必须再按自有句柄终止。
                    NativeMethods.TerminateJobObject(job, 137);
                    NativeMethods.TerminateProcess(process, 137);
                    NativeMethods.WaitForSingleObject(process, 5000);
                    NativeMethods.CloseHandle(process);
                }
                if (thread != IntPtr.Zero) NativeMethods.CloseHandle(thread);
                if (job != IntPtr.Zero) NativeMethods.CloseHandle(job);
                if (desktop != IntPtr.Zero) NativeMethods.CloseDesktop(desktop);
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
    if (-not ('RunbaSoak.Native' -as [type])) {
        Add-Type -TypeDefinition $script:NativeSource -Language CSharp -ErrorAction Stop
    }
    [RunbaSoak.Native]::InstallInterruptHandler()
} catch {
    Write-Host "P22s 初始化 Win32 辅助类失败：$($_.Exception.Message)" -ForegroundColor Red
    exit 2
}

# 确保输出数字与文件内容不受系统区域设置影响，例如小数逗号不会破坏 CSV/JSON。
$script:Invariant = [System.Globalization.CultureInfo]::InvariantCulture
$script:Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$script:Stopwatch = [System.Diagnostics.Stopwatch]
$script:Anomalies = [System.Collections.Generic.List[object]]::new()
$script:Samples = [System.Collections.Generic.List[object]]::new()
$script:Events = $null
$script:Csv = $null
$script:SoakHost = $null
$script:RunDir = $null
$script:HostStartedMonotonic = 0.0
$script:HostActiveElapsedSeconds = 0.0
$script:Report = $null
$script:ExitCode = 2

# 计算单调秒数，避免系统时钟调整影响 24 小时实际耗时与采样间隔。
function Get-MonotonicSeconds {
    return [double][System.Diagnostics.Stopwatch]::GetTimestamp() / [double][System.Diagnostics.Stopwatch]::Frequency
}

# 按 UTC ISO-8601 毫秒写入时间，报告可跨时区复核；只读取系统时钟不改动它。
function Get-UtcNowText {
    return [DateTimeOffset]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ', $script:Invariant)
}

# 不依赖 PowerShell 格式化提供程序，按固定格式输出不受区域设置影响的数字文本。
function Format-Invariant([object]$Value, [string]$Format = '') {
    if ($null -eq $Value) { return '' }
    if ($Value -is [double] -or $Value -is [single] -or $Value -is [decimal]) {
        if ($Format -ne '') { return ([double]$Value).ToString($Format, $script:Invariant) }
        return ([double]$Value).ToString('R', $script:Invariant)
    }
    if ($Value -is [int] -or $Value -is [long] -or $Value -is [uint32] -or $Value -is [uint64]) {
        return [Convert]::ToString($Value, $script:Invariant)
    }
    return [string]$Value
}

# 写 UTF-8 无 BOM 文件，避免 Windows PowerShell 默认编码污染机器可读报告。
function Write-Utf8Text([string]$Path, [string]$Text) {
    [System.IO.File]::WriteAllText($Path, $Text, $script:Utf8NoBom)
}

# 把数据对象固定写成缩进 JSON，报告与清单共用同一序列化深度。
function Write-JsonFile([string]$Path, [object]$Value) {
    $json = $Value | ConvertTo-Json -Depth 14
    Write-Utf8Text -Path $Path -Text ($json + [Environment]::NewLine)
}

# 为 CSV 字段转义双引号并按需包裹，保证日志行可直接被表格工具读取。
function ConvertTo-CsvField([object]$Value) {
    if ($null -eq $Value) { return '' }
    $text = if ($Value -is [double] -or $Value -is [single] -or $Value -is [decimal] -or $Value -is [int] -or $Value -is [long] -or $Value -is [uint32] -or $Value -is [uint64]) {
        Format-Invariant $Value
    } else {
        [string]$Value
    }
    if ($text.Contains('"')) { $text = $text.Replace('"', '""') }
    if ($text.Contains(',') -or $text.Contains('"') -or $text.Contains("`n") -or $text.Contains("`r")) {
        return '"' + $text + '"'
    }
    return $text
}

# 追加一条生命周期/异常事件到 NDJSON，写后立即 flush 以便中断时仍保留证据。
function Write-Event([string]$Kind, [hashtable]$Data = @{}) {
    if ($null -eq $script:Events) { return }
    $record = [ordered]@{
        utc = Get-UtcNowText
        monotonicSeconds = [Math]::Round((Get-MonotonicSeconds), 6)
        kind = $Kind
    }
    foreach ($key in $Data.Keys) { $record[$key] = $Data[$key] }
    $script:Events.WriteLine(($record | ConvertTo-Json -Depth 10 -Compress))
    $script:Events.Flush()
}

# 记录异常并同时写入事件流；任何一条异常都会使完整性检查失败。
function Add-Anomaly([string]$Code, [string]$Detail) {
    $item = [ordered]@{
        utc = Get-UtcNowText
        elapsedSeconds = if ($script:HostStartedMonotonic -gt 0) { [Math]::Round(((Get-MonotonicSeconds) - $script:HostStartedMonotonic), 3) } else { 0 }
        code = $Code
        detail = $Detail
    }
    $script:Anomalies.Add($item)
    Write-Host "P22s 异常 [$Code]：$Detail" -ForegroundColor Red
    Write-Event -Kind 'anomaly' -Data @{ code = $Code; detail = $Detail }
}

# 通过 PowerShell 自身目录解析主仓，显式参数必须指向包含主仓清单的绝对目录。
function Resolve-RepoRoot([string]$Explicit) {
    if ($Explicit -ne '') {
        $resolved = (Resolve-Path -LiteralPath $Explicit).Path
        if (-not (Test-Path -LiteralPath (Join-Path $resolved 'Cargo.toml') -PathType Leaf)) {
            throw "指定的主仓根缺少 Cargo.toml：$resolved"
        }
        return $resolved
    }
    $candidate = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
    if (-not (Test-Path -LiteralPath (Join-Path $candidate 'Cargo.toml') -PathType Leaf)) {
        throw "无法从脚本位置推导主仓根：$candidate"
    }
    return $candidate
}

# 解析源二进制路径，默认使用主仓 target/release；本脚本只复制已有构建，绝不调用 Cargo。
function Resolve-SourceBinary([string]$Explicit, [string]$DefaultPath, [string]$Label) {
    $path = if ($Explicit -ne '') { $Explicit } else { $DefaultPath }
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "缺少$Label：$path（本脚本不构建，请先准备已有 Release 构建或显式传入路径）"
    }
    return (Resolve-Path -LiteralPath $path).Path
}

# 计算文件 SHA-256，统一小写便于报告内直接比较。
function Get-Sha256Hex([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 读取系统版本/CPU 名称等环境信息；只读 HKLM 系统项和当前进程信息，不触碰用户数据目录。
function Get-EnvironmentInfo([string]$Repo, [string]$ScriptPath) {
    $cv = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    $osName = [string](Get-ItemProperty -LiteralPath $cv -ErrorAction SilentlyContinue).ProductName
    $displayVersion = [string](Get-ItemProperty -LiteralPath $cv -ErrorAction SilentlyContinue).DisplayVersion
    $build = [string](Get-ItemProperty -LiteralPath $cv -ErrorAction SilentlyContinue).CurrentBuild
    $ubr = [string](Get-ItemProperty -LiteralPath $cv -ErrorAction SilentlyContinue).UBR
    $cpuName = [string](Get-ItemProperty -LiteralPath 'HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0' -ErrorAction SilentlyContinue).ProcessorNameString
    $tz = [TimeZoneInfo]::Local
    return [ordered]@{
        osName = $osName
        osVersion = [System.Environment]::OSVersion.VersionString
        osDisplayVersion = $displayVersion
        osBuild = if ($ubr -ne '') { "$build.$ubr" } else { $build }
        osArchitecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
        processArchitecture = [System.Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString()
        cpuName = $cpuName.Trim()
        logicalProcessors = [Environment]::ProcessorCount
        physicalMemoryBytes = [RunbaSoak.Native]::GetPhysicalMemoryBytes()
        physicalMemoryGiB = [Math]::Round(([RunbaSoak.Native]::GetPhysicalMemoryBytes() / 1GB), 3)
        powerShellVersion = $PSVersionTable.PSVersion.ToString()
        dotnetVersion = [System.Runtime.InteropServices.RuntimeInformation]::FrameworkDescription
        timeZoneId = $tz.Id
        utcOffset = $tz.GetUtcOffset([DateTimeOffset]::UtcNow).ToString()
        repoRoot = $Repo
        scriptPath = $ScriptPath
        scriptSha256 = Get-Sha256Hex $ScriptPath
        capturedUtc = Get-UtcNowText
    }
}

# 在 target/soak 下创建唯一运行目录；时间戳+PID+随机后缀避免并行或复跑覆盖证据。
function New-SoakRun([string]$Repo) {
    $soakRoot = Join-Path $Repo 'target\soak'
    New-Item -ItemType Directory -Path $soakRoot -Force | Out-Null
    for ($attempt = 0; $attempt -lt 20; $attempt++) {
        $stamp = [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssfffZ', $script:Invariant)
        $suffix = [Guid]::NewGuid().ToString('N').Substring(0, 8)
        $candidate = Join-Path $soakRoot ("{0}-pid{1}-{2}" -f $stamp, $PID, $suffix)
        if (-not (Test-Path -LiteralPath $candidate)) {
            New-Item -ItemType Directory -Path $candidate | Out-Null
            New-Item -ItemType Directory -Path (Join-Path $candidate 'bin') | Out-Null
            New-Item -ItemType Directory -Path (Join-Path $candidate 'logs') | Out-Null
            New-Item -ItemType Directory -Path (Join-Path $candidate 'isolated-root') | Out-Null
            return $candidate
        }
    }
    throw "无法在 target/soak 下创建唯一运行目录：$soakRoot"
}

# 把源二进制复制到唯一运行目录并核对复制前后哈希一致，之后所有运行只用固定副本。
function Copy-PinnedBinary([string]$Source, [string]$Destination) {
    $sourceHash = Get-Sha256Hex $Source
    Copy-Item -LiteralPath $Source -Destination $Destination -Force
    $pinnedHash = Get-Sha256Hex $Destination
    if ($pinnedHash -ne $sourceHash) {
        throw "固定副本哈希与源不一致：$Source -> $Destination"
    }
    return [ordered]@{
        sourcePath = $Source
        sourceSha256 = $sourceHash
        pinnedPath = $Destination
        pinnedSha256Before = $pinnedHash
        pinnedSha256After = $null
        pinnedHashUnchanged = $false
    }
}

# 以无窗口同步子进程执行 status/quit 客户端命令；客户端是前台短命令，不创建后台助手。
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

# 读取重定向日志尾部供报告诊断；共享只读方式允许宿主仍持有写入句柄时安全读取。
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

# 可打断的等待函数：每 200ms 检查 Ctrl+C 标志与自己的宿主是否退出，避免长间隔下迟钝。
function Wait-UntilOrInterrupt([double]$TargetMonotonic, [object]$HostObject) {
    while ($true) {
        if ([RunbaSoak.Native]::InterruptRequested) { return 'interrupted' }
        if (-not $HostObject.HostAlive()) { return 'exited' }
        $now = Get-MonotonicSeconds
        if ($now -ge $TargetMonotonic) { return 'ready' }
        $remainingMs = [Math]::Min(200.0, [Math]::Max(1.0, ($TargetMonotonic - $now) * 1000.0))
        Start-Sleep -Milliseconds ([int][Math]::Ceiling($remainingMs))
    }
}

# 计算百分位数（线性插值），用于报告 CPU 与资源的尾部分布而非只看平均值。
function Get-Percentile([double[]]$Values, [double]$Fraction) {
    if ($null -eq $Values -or $Values.Count -eq 0) { return $null }
    $sorted = @($Values | Sort-Object)
    if ($sorted.Count -eq 1) { return [double]$sorted[0] }
    $position = ($sorted.Count - 1) * $Fraction
    $lower = [int][Math]::Floor($position)
    $upper = [int][Math]::Ceiling($position)
    if ($lower -eq $upper) { return [double]$sorted[$lower] }
    $weight = $position - $lower
    return [double]$sorted[$lower] * (1.0 - $weight) + [double]$sorted[$upper] * $weight
}

# 对对象数组按字段求和；空进程列表返回 0，避免 StrictMode 下 Measure-Object 缺少 Sum 属性。
function Get-PropertySum([object[]]$Items, [string]$Property) {
    $sum = 0.0
    if ($null -eq $Items) { return 0.0 }
    foreach ($item in $Items) {
        $propertyInfo = $item.PSObject.Properties[$Property]
        if ($null -ne $propertyInfo -and $null -ne $propertyInfo.Value) {
            $sum += [double]$propertyInfo.Value
        }
    }
    return $sum
}

# 线性回归斜率用于粗略识别整段常驻期间的持续内存/句柄漂移，不把短期波动当泄漏结论。
function Get-LinearSlopePerHour([object[]]$Points) {
    if ($null -eq $Points -or $Points.Count -lt 2) { return $null }
    $n = [double]$Points.Count
    $sumX = 0.0; $sumY = 0.0; $sumXy = 0.0; $sumXx = 0.0
    foreach ($point in $Points) {
        $x = [double]$point.X
        $y = [double]$point.Y
        $sumX += $x; $sumY += $y; $sumXy += $x * $y; $sumXx += $x * $x
    }
    $denominator = ($n * $sumXx) - ($sumX * $sumX)
    if ([Math]::Abs($denominator) -lt 1e-12) { return $null }
    return (($n * $sumXy) - ($sumX * $sumY)) / $denominator
}

# 汇总数值序列的最小、均值、最大与 P95；空序列返回 null，避免短测误报指标。
function Get-SeriesSummary([object[]]$Values) {
    $clean = @($Values | Where-Object { $null -ne $_ } | ForEach-Object { [double]$_ })
    if ($clean.Count -eq 0) {
        return [ordered]@{ count = 0; min = $null; mean = $null; max = $null; p95 = $null }
    }
    $sum = 0.0
    foreach ($value in $clean) { $sum += $value }
    return [ordered]@{
        count = $clean.Count
        min = [Math]::Round(($clean | Measure-Object -Minimum).Minimum, 6)
        mean = [Math]::Round(($sum / $clean.Count), 6)
        max = [Math]::Round(($clean | Measure-Object -Maximum).Maximum, 6)
        p95 = [Math]::Round((Get-Percentile -Values ([double[]]$clean) -Fraction 0.95), 6)
    }
}

# 采集一次完整样本：先确认宿主存活，再调用 status 核对 PID/profile/可见性，最后读取本 Job 资源。
function Capture-Sample([int]$Index) {
    $sampleMonotonic = Get-MonotonicSeconds
    $elapsed = $sampleMonotonic - $script:HostStartedMonotonic
    $utc = Get-UtcNowText
    $alive = $script:SoakHost.HostAlive()
    if (-not $alive) {
        $exit = $script:SoakHost.WaitForExit(0)
        Add-Anomaly 'host-exited-early' ("采样前宿主已退出，exitCode={0}" -f $exit.ExitCode)
        return $null
    }
    $statusResult = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('status', '--profile', $script:ProfileName) -TimeoutMs 15000 -WorkingDirectory $script:RunDir
    $statusOk = $false
    $statusObj = $null
    $statusProblem = ''
    if ($statusResult.timedOut) {
        $statusProblem = 'status 客户端超时'
    } elseif ($statusResult.exitCode -ne 0) {
        $statusProblem = "status 退出码 $($statusResult.exitCode)：$($statusResult.stderr.Trim())"
    } else {
        try {
            $statusObj = $statusResult.stdout | ConvertFrom-Json -Depth 12
            $statusOk = ($statusObj.running -eq $true) -and ([uint32]$statusObj.pid -eq [uint32]$script:SoakHost.HostPid) -and ($statusObj.profile -eq $script:ProfileName)
            if (-not $statusOk) {
                $statusProblem = "status 字段不一致：running=$($statusObj.running)，pid=$($statusObj.pid)（期望 $($script:SoakHost.HostPid)），profile=$($statusObj.profile)"
            }
        } catch {
            $statusProblem = "status JSON 解析失败：$($_.Exception.Message)"
        }
    }
    if (-not $statusOk) {
        Add-Anomaly 'status-invalid' $statusProblem
        return $null
    }
    if ($statusObj.visible -ne $false) {
        Add-Anomaly 'host-visible' "隐藏常驻期间 status.visible 变为 $($statusObj.visible)"
        return $null
    }

    $snapshot = $script:SoakHost.Sample()
    if (-not $snapshot.HostAlive) {
        Add-Anomaly 'host-exited-early' ("采样期间宿主已退出，exitCode={0}" -f $snapshot.HostExitCode)
        return $null
    }
    $hostStatsList = @($snapshot.Processes | Where-Object { $_.IsHost })
    if ($hostStatsList.Count -lt 1) {
        Add-Anomaly 'host-stats-missing' 'Job 采样中缺少宿主进程统计'
        return $null
    }
    $hostStats = $hostStatsList[0]
    $workerStats = @($snapshot.Processes | Where-Object { (-not $_.IsHost) -and ($_.ExecutablePath -ieq $script:PinnedWorker) })
    # Windows 控制台子系统会为 CREATE_NO_WINDOW 宿主自动挂接 conhost；它是本次 Job 内的系统辅助进程，单列而不冒充插件 worker。
    $helperStats = @($snapshot.Processes | Where-Object { (-not $_.IsHost) -and ($_.ExecutablePath -ieq $script:ExpectedConhostPath) })
    $unexpected = @($snapshot.Processes | Where-Object { (-not $_.IsHost) -and ($_.ExecutablePath -ine $script:PinnedWorker) -and ($_.ExecutablePath -ine $script:ExpectedConhostPath) })
    if ($unexpected.Count -gt 0) {
        Add-Anomaly 'unexpected-job-process' ("Job 中出现非固定 worker/系统 conhost 的进程：{0}" -f (($unexpected | ForEach-Object { "$($_.Pid)=$($_.ExecutablePath)" }) -join '; '))
        return $null
    }

    $hostPrivate = [double]$hostStats.PrivateBytes / 1MB
    $hostWorking = [double]$hostStats.WorkingSetBytes / 1MB
    $workerPrivate = (Get-PropertySum $workerStats 'PrivateBytes') / 1MB
    $workerWorking = (Get-PropertySum $workerStats 'WorkingSetBytes') / 1MB
    $helperPrivate = (Get-PropertySum $helperStats 'PrivateBytes') / 1MB
    $helperWorking = (Get-PropertySum $helperStats 'WorkingSetBytes') / 1MB
    $workerHandles = [int64](Get-PropertySum $workerStats 'HandleCount')
    $helperHandles = [int64](Get-PropertySum $helperStats 'HandleCount')
    $workerIoRead = [int64](Get-PropertySum $workerStats 'IoReadBytes')
    $workerIoWrite = [int64](Get-PropertySum $workerStats 'IoWriteBytes')
    $workerIoOther = [int64](Get-PropertySum $workerStats 'IoOtherBytes')
    $workerPids = @($workerStats | ForEach-Object { [uint32]$_.Pid } | Sort-Object)
    $helperPids = @($helperStats | ForEach-Object { [uint32]$_.Pid } | Sort-Object)
    $jobCpuSeconds = ([double]$snapshot.JobTotalUserTime100ns + [double]$snapshot.JobTotalKernelTime100ns) / 10000000.0
    $hostCpuSeconds = [double]$hostStats.TotalCpuSeconds

    $cpuRaw = $null
    $cpuNormalized = $null
    if ($script:Samples.Count -gt 0) {
        $prev = $script:Samples[$script:Samples.Count - 1]
        $wallDelta = $elapsed - [double]$prev.elapsedSeconds
        $cpuDelta = $jobCpuSeconds - [double]$prev.jobCpuSeconds
        if ($wallDelta -gt 0) {
            if ($cpuDelta -lt 0) {
                Add-Anomaly 'job-cpu-regressed' "Job 累计 CPU 时间回退：$($prev.jobCpuSeconds) -> $jobCpuSeconds"
                return $null
            }
            $cpuRaw = ($cpuDelta / $wallDelta) * 100.0
            $cpuNormalized = $cpuRaw / [double]$script:Environment.logicalProcessors
        }
    }

    $row = [ordered]@{
        sampleIndex = $Index
        utc = $utc
        elapsedSeconds = [Math]::Round($elapsed, 6)
        hostAlive = $true
        statusOk = $true
        statusLatencyMs = $statusResult.elapsedMs
        hostPid = [uint32]$script:SoakHost.HostPid
        jobActiveProcesses = [uint32]$snapshot.JobActiveProcesses
        jobProcessCount = [int]$snapshot.Processes.Length
        workerCount = $workerStats.Count
        workerPids = ($workerPids -join ';')
        helperCount = $helperStats.Count
        helperPids = ($helperPids -join ';')
        visible = [bool]$statusObj.visible
        shortcutState = [string]$statusObj.shortcut.state
        trayAvailable = [bool]$statusObj.tray.available
        hostCpuSeconds = [Math]::Round($hostCpuSeconds, 6)
        jobCpuSeconds = [Math]::Round($jobCpuSeconds, 6)
        cpuRawPercent = if ($null -eq $cpuRaw) { $null } else { [Math]::Round($cpuRaw, 6) }
        cpuNormalizedPercent = if ($null -eq $cpuNormalized) { $null } else { [Math]::Round($cpuNormalized, 6) }
        hostPrivateMiB = [Math]::Round($hostPrivate, 6)
        hostWorkingSetMiB = [Math]::Round($hostWorking, 6)
        workerPrivateMiB = [Math]::Round($workerPrivate, 6)
        workerWorkingSetMiB = [Math]::Round($workerWorking, 6)
        helperPrivateMiB = [Math]::Round($helperPrivate, 6)
        helperWorkingSetMiB = [Math]::Round($helperWorking, 6)
        combinedPrivateMiB = [Math]::Round(($hostPrivate + $workerPrivate + $helperPrivate), 6)
        combinedWorkingSetMiB = [Math]::Round(($hostWorking + $workerWorking + $helperWorking), 6)
        hostHandles = [uint32]$hostStats.HandleCount
        workerHandles = [int64]$workerHandles
        helperHandles = [int64]$helperHandles
        hostIoReadBytes = [uint64]$hostStats.IoReadBytes
        hostIoWriteBytes = [uint64]$hostStats.IoWriteBytes
        hostIoOtherBytes = [uint64]$hostStats.IoOtherBytes
        workerIoReadBytes = [uint64]$workerIoRead
        workerIoWriteBytes = [uint64]$workerIoWrite
        workerIoOtherBytes = [uint64]$workerIoOther
    }
    $script:Samples.Add($row)

    $fields = foreach ($column in $script:CsvHeader) { ConvertTo-CsvField $row[$column] }
    $script:Csv.WriteLine(($fields -join ','))
    $script:Csv.Flush()
    Write-Event -Kind 'sample' -Data @{
        index = $Index
        elapsedSeconds = $row.elapsedSeconds
        hostAlive = $true
        statusOk = $true
        workers = $workerStats.Count
        helpers = $helperStats.Count
        hostPrivateMiB = $row.hostPrivateMiB
        cpuNormalizedPercent = $row.cpuNormalizedPercent
    }
    return $row
}

# 统计隔离根内文件数与字节数，作为“实际数据只落入隔离根”的正面证据（不读取文件内容）。
function Get-DirectoryStats([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) {
        return [ordered]@{ exists = $false; fileCount = 0; bytes = 0 }
    }
    $files = @(Get-ChildItem -LiteralPath $Path -Recurse -File -Force -ErrorAction SilentlyContinue)
    $bytes = 0L
    foreach ($file in $files) { $bytes += [int64]$file.Length }
    return [ordered]@{ exists = $true; fileCount = $files.Count; bytes = $bytes }
}

# 严格删除隔离根，带有限重试处理 SQLite/日志句柄刚释放的短暂占用；失败会记录为清理异常。
function Remove-IsolatedRootStrict([string]$Path) {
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

# 执行优雅退出并兜底终止 Job；同时核对退出码、清理标记、Job 空进程与句柄关闭。
function Complete-Cleanup([bool]$AttemptQuit) {
    $cleanup = [ordered]@{
        quitAttempted = $false
        quitTimedOut = $false
        quitExitCode = $null
        quitStdout = ''
        quitStderr = ''
        hostExitWaited = $false
        hostExitCode = $null
        hostStdoutCleanMarker = $false
        hostStdoutTail = ''
        hostStderrTail = ''
        jobProcessesAfterQuit = @()
        fallbackTerminateUsed = $false
        jobProcessesAfterTerminate = @()
        processHandleClosed = $false
        jobHandleClosed = $false
        desktopClosed = $false
        handlesAllClosed = $false
        isolatedRootRemoved = $false
        isolatedRootStats = $null
        pinnedRunbaSha256After = $null
        pinnedWorkerSha256After = $null
        pinnedHashesUnchanged = $false
        currentDesktopAfter = ''
        currentDesktopUnchanged = $false
    }
    if ($null -ne $script:SoakHost) {
        if ($AttemptQuit -and $script:SoakHost.HostAlive()) {
            $cleanup.quitAttempted = $true
            $quitResult = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('quit', '--profile', $script:ProfileName) -TimeoutMs ($script:QuitTimeoutSeconds * 1000) -WorkingDirectory $script:RunDir
            $cleanup.quitTimedOut = $quitResult.timedOut
            $cleanup.quitExitCode = $quitResult.exitCode
            $cleanup.quitStdout = $quitResult.stdout.Trim()
            $cleanup.quitStderr = $quitResult.stderr.Trim()
            Write-Event -Kind 'quit-request' -Data @{ exitCode = $quitResult.exitCode; timedOut = $quitResult.timedOut; elapsedMs = $quitResult.elapsedMs }
            if ($quitResult.timedOut -or $quitResult.exitCode -ne 0) {
                Add-Anomaly 'quit-failed' "quit 请求失败：timedOut=$($quitResult.timedOut) exitCode=$($quitResult.exitCode) stderr=$($quitResult.stderr.Trim())"
            }
        }
        $wait = $script:SoakHost.WaitForExit($script:QuitTimeoutSeconds * 1000)
        $cleanup.hostExitWaited = $wait.Exited
        if ($wait.Exited) { $cleanup.hostExitCode = $wait.ExitCode }
        if (-not $wait.Exited) {
            Add-Anomaly 'host-exit-timeout' "宿主未在 $($script:QuitTimeoutSeconds) 秒内退出"
            $cleanup.fallbackTerminateUsed = $true
            [void]$script:SoakHost.TerminateJob(137)
            try {
                $afterTerminate = $script:SoakHost.Sample()
                $cleanup.jobProcessesAfterTerminate = @($afterTerminate.ProcessIds | ForEach-Object { [uint32]$_ })
            } catch {
                Add-Anomaly 'job-sample-after-terminate-failed' $_.Exception.Message
            }
        } else {
            try {
                $afterQuit = $script:SoakHost.Sample()
                $cleanup.jobProcessesAfterQuit = @($afterQuit.ProcessIds | ForEach-Object { [uint32]$_ })
                if ($cleanup.jobProcessesAfterQuit.Count -gt 0) {
                    Add-Anomaly 'job-not-empty-after-quit' ("退出后 Job 仍有进程：{0}" -f ($cleanup.jobProcessesAfterQuit -join ','))
                    $cleanup.fallbackTerminateUsed = $true
                    [void]$script:SoakHost.TerminateJob(137)
                    Start-Sleep -Milliseconds 300
                    $afterTerminate = $script:SoakHost.Sample()
                    $cleanup.jobProcessesAfterTerminate = @($afterTerminate.ProcessIds | ForEach-Object { [uint32]$_ })
                }
            } catch {
                Add-Anomaly 'job-sample-after-quit-failed' $_.Exception.Message
            }
        }
        $close = $script:SoakHost.CloseResources()
        $cleanup.processHandleClosed = $close.ProcessHandleClosed
        $cleanup.jobHandleClosed = $close.JobHandleClosed
        $cleanup.desktopClosed = $close.DesktopClosed
        $cleanup.handlesAllClosed = $close.AllClosed
        if (-not $close.AllClosed) {
            Add-Anomaly 'handle-close-failed' "句柄关闭失败：process=$($close.ProcessHandleClosed) job=$($close.JobHandleClosed) desktop=$($close.DesktopClosed)"
        }
    } else {
        $cleanup.handlesAllClosed = $true
    }
    $logs = Join-Path $script:RunDir 'logs'
    $stdoutPath = Join-Path $logs 'host.stdout.log'
    $stderrPath = Join-Path $logs 'host.stderr.log'
    $cleanup.hostStdoutTail = Read-LogTail $stdoutPath
    $cleanup.hostStderrTail = Read-LogTail $stderrPath
    $cleanup.hostStdoutCleanMarker = ($cleanup.hostStdoutTail -match '有序退出') -and ($cleanup.hostStdoutTail -match '清理=true')
    if ($null -ne $cleanup.hostExitCode -and $cleanup.hostExitCode -ne 0) {
        Add-Anomaly 'host-exit-code' "宿主退出码非零：$($cleanup.hostExitCode)"
    }
    if (-not $cleanup.hostStdoutCleanMarker) {
        Add-Anomaly 'cleanup-marker-missing' '宿主 stdout 缺少“有序退出/清理=true”标记'
    }
    $isolatedRoot = Join-Path $script:RunDir 'isolated-root'
    $cleanup.isolatedRootStats = Get-DirectoryStats $isolatedRoot
    if (-not $cleanup.isolatedRootStats.exists -or $cleanup.isolatedRootStats.fileCount -eq 0) {
        Add-Anomaly 'isolated-root-unused' '隔离根不存在或未产生任何文件'
    }
    $cleanup.isolatedRootRemoved = Remove-IsolatedRootStrict $isolatedRoot
    if (-not $cleanup.isolatedRootRemoved) {
        Add-Anomaly 'isolated-root-remove-failed' "隔离根清理失败：$isolatedRoot"
    }
    if ($script:PinnedRunba -and (Test-Path -LiteralPath $script:PinnedRunba -PathType Leaf)) {
        $cleanup.pinnedRunbaSha256After = Get-Sha256Hex $script:PinnedRunba
    }
    if ($script:PinnedWorker -and (Test-Path -LiteralPath $script:PinnedWorker -PathType Leaf)) {
        $cleanup.pinnedWorkerSha256After = Get-Sha256Hex $script:PinnedWorker
    }
    $cleanup.pinnedHashesUnchanged = ($null -ne $script:PinnedRunbaInfo) -and ($null -ne $script:PinnedWorkerInfo) -and
        ($null -ne $cleanup.pinnedRunbaSha256After) -and ($null -ne $cleanup.pinnedWorkerSha256After) -and
        ($cleanup.pinnedRunbaSha256After -eq $script:PinnedRunbaInfo.pinnedSha256Before) -and
        ($cleanup.pinnedWorkerSha256After -eq $script:PinnedWorkerInfo.pinnedSha256Before)
    if ($cleanup.pinnedRunbaSha256After -and $cleanup.pinnedWorkerSha256After -and (-not $cleanup.pinnedHashesUnchanged)) {
        Add-Anomaly 'pinned-hash-changed' '运行期间固定复制的二进制哈希发生变化'
    }
    $cleanup.currentDesktopAfter = [RunbaSoak.Native]::GetCurrentDesktopName()
    $cleanup.currentDesktopUnchanged = ($cleanup.currentDesktopAfter -eq $script:DesktopBefore)
    if (-not $cleanup.currentDesktopUnchanged) {
        Add-Anomaly 'current-desktop-changed' "当前桌面在运行后变化：$($script:DesktopBefore) -> $($cleanup.currentDesktopAfter)"
    }
    return $cleanup
}

# 生成趋势与目标评估；明确区分运行完整性 pass 与计划性能目标是否达到，避免混写。
function New-ResourceSummary {
    $steady = @($script:Samples | Where-Object { ([double]$_.elapsedSeconds -ge $script:WarmupSeconds) -and ($null -ne $_.cpuNormalizedPercent) })
    $cpuNorm = @($steady | ForEach-Object { [double]$_.cpuNormalizedPercent })
    $cpuRaw = @($steady | ForEach-Object { [double]$_.cpuRawPercent })
    $hostPrivate = @($script:Samples | ForEach-Object { [double]$_.hostPrivateMiB })
    $combinedPrivate = @($script:Samples | ForEach-Object { [double]$_.combinedPrivateMiB })
    $hostWorking = @($script:Samples | ForEach-Object { [double]$_.hostWorkingSetMiB })
    $handles = @($script:Samples | ForEach-Object { [double]($_.hostHandles + $_.workerHandles + $_.helperHandles) })
    $hostPoints = @($steady | ForEach-Object { [pscustomobject]@{ X = ([double]$_.elapsedSeconds / 3600.0); Y = [double]$_.hostPrivateMiB } })
    $combinedPoints = @($steady | ForEach-Object { [pscustomobject]@{ X = ([double]$_.elapsedSeconds / 3600.0); Y = [double]$_.combinedPrivateMiB } })
    $handlePoints = @($steady | ForEach-Object { [pscustomobject]@{ X = ([double]$_.elapsedSeconds / 3600.0); Y = [double]($_.hostHandles + $_.workerHandles + $_.helperHandles) } })
    $cpuSummary = Get-SeriesSummary $cpuNorm
    $cpuRawSummary = Get-SeriesSummary $cpuRaw
    $hostPrivateSummary = Get-SeriesSummary $hostPrivate
    $combinedPrivateSummary = Get-SeriesSummary $combinedPrivate
    $hostWorkingSummary = Get-SeriesSummary $hostWorking
    $handleSummary = Get-SeriesSummary $handles
    $workerSeen = @($script:Samples | Where-Object { [int]$_.workerCount -gt 0 }).Count
    $helperSeen = @($script:Samples | Where-Object { [int]$_.helperCount -gt 0 }).Count
    $cpuMet = ($null -ne $cpuSummary.mean) -and ([double]$cpuSummary.mean -le $script:TargetCpuIdlePercent)
    $memoryMet = ($null -ne $combinedPrivateSummary.max) -and ([double]$combinedPrivateSummary.max -le $script:TargetPrivateMemoryMiB)
    return [ordered]@{
        sampleCount = $script:Samples.Count
        steadyStateSampleCount = $steady.Count
        warmupSeconds = $script:WarmupSeconds
        workerObservedSamples = $workerSeen
        expectedHelperObservedSamples = $helperSeen
        expectedOsHelper = $script:ExpectedConhostPath
        cpuRawPercent = $cpuRawSummary
        cpuNormalizedPercent = $cpuSummary
        hostPrivateMiB = $hostPrivateSummary
        hostWorkingSetMiB = $hostWorkingSummary
        combinedPrivateMiB = $combinedPrivateSummary
        combinedHandles = $handleSummary
        hostPrivateTrendMiBPerHour = if ($null -eq ($s = Get-LinearSlopePerHour $hostPoints)) { $null } else { [Math]::Round($s, 6) }
        combinedPrivateTrendMiBPerHour = if ($null -eq ($s = Get-LinearSlopePerHour $combinedPoints)) { $null } else { [Math]::Round($s, 6) }
        combinedHandlesTrendPerHour = if ($null -eq ($s = Get-LinearSlopePerHour $handlePoints)) { $null } else { [Math]::Round($s, 6) }
        targets = [ordered]@{
            cpuIdlePercentTarget = $script:TargetCpuIdlePercent
            cpuIdleTargetMet = $cpuMet
            privateMemoryMiBTarget = $script:TargetPrivateMemoryMiB
            privateMemoryTargetMet = $memoryMet
            note = 'CPU 目标按逻辑处理器归一化均值评估；私有内存含宿主、固定 worker 与本 Job 内系统 conhost，计划中的争取值单独报告，不改变运行完整性 pass 的定义。'
        }
    }
}

# 组装并落盘最终报告；所有布尔判定显式列出，只有完整 24 小时且全部完整性项为真时 pass 才为 true。
function Write-FinalReport([string]$Verdict, [string]$Status, [object]$Cleanup, [object]$Environment, [object]$Manifest, [string]$ErrorMessage = '') {
    $elapsedTotal = if ($script:HostStartedMonotonic -gt 0) { (Get-MonotonicSeconds) - $script:HostStartedMonotonic } else { 0.0 }
    $hostActiveElapsed = [double]$script:HostActiveElapsedSeconds
    $durationQualified = ($DurationSeconds -ge $script:RequiredSoakSeconds) -and ($hostActiveElapsed -ge $script:RequiredSoakSeconds)
    $criteria = [ordered]@{
        durationAtLeast24Hours = $durationQualified
        allowShortRun = [bool]$AllowShortRun
        noAnomalies = ($script:Anomalies.Count -eq 0)
        statusSamplesPresent = ($script:Samples.Count -gt 0)
        hostAliveAllSamples = (($script:Samples.Count -gt 0) -and (@($script:Samples | Where-Object { -not $_.hostAlive }).Count -eq 0))
        statusOkAllSamples = (($script:Samples.Count -gt 0) -and (@($script:Samples | Where-Object { -not $_.statusOk }).Count -eq 0))
        gracefulQuitExitZero = ($null -ne $Cleanup) -and ($Cleanup.hostExitCode -eq 0)
        hostCleanupMarker = ($null -ne $Cleanup) -and [bool]$Cleanup.hostStdoutCleanMarker
        jobProcessesEmptyAfterQuit = ($null -ne $Cleanup) -and ($Cleanup.jobProcessesAfterQuit.Count -eq 0)
        cleanupHandlesClosed = ($null -ne $Cleanup) -and [bool]$Cleanup.handlesAllClosed
        isolatedRootRemoved = ($null -ne $Cleanup) -and [bool]$Cleanup.isolatedRootRemoved
        pinnedHashesUnchanged = ($null -ne $Cleanup) -and [bool]$Cleanup.pinnedHashesUnchanged
        currentDesktopUnchanged = ($null -ne $Cleanup) -and [bool]$Cleanup.currentDesktopUnchanged
        isolatedRootUsed = ($null -ne $Cleanup) -and ($null -ne $Cleanup.isolatedRootStats) -and [bool]$Cleanup.isolatedRootStats.exists -and ($Cleanup.isolatedRootStats.fileCount -gt 0)
    }
    $integrityPass = $true
    foreach ($key in @('noAnomalies', 'statusSamplesPresent', 'hostAliveAllSamples', 'statusOkAllSamples', 'gracefulQuitExitZero', 'hostCleanupMarker', 'jobProcessesEmptyAfterQuit', 'cleanupHandlesClosed', 'isolatedRootRemoved', 'pinnedHashesUnchanged', 'currentDesktopUnchanged', 'isolatedRootUsed')) {
        if (-not $criteria[$key]) { $integrityPass = $false }
    }
    if ($Verdict -ne 'pass' -and $Verdict -ne 'validation-pass') { $integrityPass = $false }
    $pass = $integrityPass -and $durationQualified -and ($Verdict -eq 'pass')
    $validationPass = [bool]$AllowShortRun -and $integrityPass -and ($Verdict -eq 'validation-pass')
    $resource = New-ResourceSummary
    $finishedUtc = Get-UtcNowText
    $report = [ordered]@{
        schemaVersion = 1
        kind = 'runba-windows-soak'
        task = 'P22s'
        verdict = $Verdict
        status = $Status
        pass = $pass
        validationPass = $validationPass
        integrityPass = $integrityPass
        error = $ErrorMessage
        requestedDurationSeconds = $DurationSeconds
        requiredSoakSeconds = $script:RequiredSoakSeconds
        durationQualified = $durationQualified
        hostActiveMonotonicSeconds = [Math]::Round($hostActiveElapsed, 6)
        totalScriptMonotonicSeconds = [Math]::Round($elapsedTotal, 6)
        actualMonotonicSeconds = [Math]::Round($hostActiveElapsed, 6)
        startedUtc = if ($null -ne $Manifest) { $Manifest.startedUtc } else { $null }
        finishedUtc = $finishedUtc
        profile = $script:ProfileName
        shortcut = $Shortcut
        privateDesktop = if ($null -ne $script:SoakHost) { $script:SoakHost.DesktopName } else { $script:DesktopName }
        isolatedRoot = Join-Path $script:RunDir 'isolated-root'
        runDirectory = $script:RunDir
        pinnedRunba = $script:PinnedRunba
        pinnedWorker = $script:PinnedWorker
        environment = $Environment
        manifest = $Manifest
        criteria = $criteria
        lastStatus = if ($script:Samples.Count -gt 0) {
            $last = $script:Samples[$script:Samples.Count - 1]
            [ordered]@{
                utc = $last.utc
                elapsedSeconds = $last.elapsedSeconds
                hostPid = $last.hostPid
                visible = $last.visible
                shortcutState = $last.shortcutState
                trayAvailable = $last.trayAvailable
                statusLatencyMs = $last.statusLatencyMs
            }
        } else { $null }
        limitations = @(
            'GPU 与共享工作集拆分未采集：轻量脚本只通过自有进程句柄/JOBOBJECT 采样 CPU、PrivateUsage、WorkingSet、句柄和 IO。',
            '私有桌面无交互输入，不验证真实托盘菜单、热键触发与剪贴板；这些属于 P23/P25 或插件验收。',
            '本轮只在 Windows x64 实测，且无插件常驻，不覆盖插件 worker 长期运行；脚本会固定复制 worker 并在 worker 出现时纳入监控。'
        )
        anomalies = $script:Anomalies
        cleanup = $Cleanup
        resources = $resource
        safety = [ordered]@{
            clipboardEnabled = $false
            clipboardHistoryConfig = 'Test/isolated default deny'
            hotkeyActionsSent = 0
            toggleCalls = 0
            rebindCalls = 0
            realUserDataAccessed = $false
            globalSystemTracing = $false
            elevationUsed = $false
            currentDesktopBefore = $script:DesktopBefore
            currentDesktopAfter = if ($null -ne $Cleanup) { $Cleanup.currentDesktopAfter } else { [RunbaSoak.Native]::GetCurrentDesktopName() }
            windowStation = [RunbaSoak.Native]::GetCurrentWindowStationName()
            monitoredProcesses = '仅本次 CreateProcessW 创建并加入 Job Object 的 runba、后续 worker 与系统 conhost；不扫描系统其他进程'
            expectedOsHelper = $script:ExpectedConhostPath
            isolatedRootUnderRunDirectory = ($script:RunDir -ne $null) -and ((Join-Path $script:RunDir 'isolated-root').StartsWith($script:RunDir, [System.StringComparison]::OrdinalIgnoreCase))
            noBuildInvoked = $true
            noRealUserDataDirectoryRead = $true
        }
        eventsPath = Join-Path $script:RunDir 'events.ndjson'
        samplesPath = Join-Path $script:RunDir 'samples.csv'
        manifestPath = Join-Path $script:RunDir 'manifest.json'
    }
    $script:Report = $report
    Write-JsonFile -Path (Join-Path $script:RunDir 'report.json') -Value $report
    return $report
}

# 参数前置校验放在创建目录之前，错误参数不应产生误导性的“失败验收”报告。
if ($DurationSeconds -lt 1) { Write-Host 'DurationSeconds 必须大于 0' -ForegroundColor Red; exit 2 }
if ($SampleIntervalSeconds -lt 1) { Write-Host 'SampleIntervalSeconds 必须大于 0' -ForegroundColor Red; exit 2 }
if ($WarmupSeconds -lt 0) { Write-Host 'WarmupSeconds 不能为负' -ForegroundColor Red; exit 2 }
if ($StartupTimeoutSeconds -lt 1 -or $QuitTimeoutSeconds -lt 1) { Write-Host '启动/退出超时必须大于 0' -ForegroundColor Red; exit 2 }
if ($DurationSeconds -lt $script:RequiredSoakSeconds -and -not $AllowShortRun) {
    Write-Host "拒绝把 $DurationSeconds 秒运行当作 24 小时验收；如需短测请显式传 -AllowShortRun" -ForegroundColor Red
    exit 2
}
if ($ProfileName -eq '') {
    $ProfileName = 'soak-' + [DateTime]::UtcNow.ToString('yyyyMMddHHmmss', $script:Invariant) + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 6)
}
if ($ProfileName -notmatch '^[A-Za-z0-9._-]{1,64}$') {
    Write-Host "profile 只允许 ASCII 字母、数字、点、下划线和连字符且不超过 64 字节：$ProfileName" -ForegroundColor Red
    exit 2
}

$script:ProfileName = $ProfileName
$script:RunDir = $null
$script:PinnedRunba = $null
$script:PinnedWorker = $null
$script:PinnedRunbaInfo = $null
$script:PinnedWorkerInfo = $null
$script:DesktopName = 'RunbaSoak-' + $PID + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
$script:DesktopBefore = [RunbaSoak.Native]::GetCurrentDesktopName()
$script:ExpectedConhostPath = Join-Path ([Environment]::SystemDirectory) 'conhost.exe'
$script:Environment = $null
$script:Manifest = $null
$script:Cleanup = $null
$script:Verdict = 'fail'
$script:Status = 'failed'
$script:ErrorMessage = ''

try {
    $repo = Resolve-RepoRoot -Explicit $RepoRoot
    $scriptPath = (Resolve-Path -LiteralPath $PSCommandPath).Path
    $defaultRunba = Join-Path $repo 'target\release\runba.exe'
    $defaultWorker = Join-Path $repo 'target\release\runba-script-worker.exe'
    $sourceRunba = Resolve-SourceBinary -Explicit $RunbaBin -DefaultPath $defaultRunba -Label 'Release runba'
    $sourceWorker = Resolve-SourceBinary -Explicit $WorkerBin -DefaultPath $defaultWorker -Label 'Release runba-script-worker'
    $script:Environment = Get-EnvironmentInfo -Repo $repo -ScriptPath $scriptPath
    $script:RunDir = New-SoakRun -Repo $repo
    $runId = Split-Path -Leaf $script:RunDir
    $script:PinnedRunba = Join-Path $script:RunDir 'bin\runba.exe'
    $script:PinnedWorker = Join-Path $script:RunDir 'bin\runba-script-worker.exe'
    $script:PinnedRunbaInfo = Copy-PinnedBinary -Source $sourceRunba -Destination $script:PinnedRunba
    $script:PinnedWorkerInfo = Copy-PinnedBinary -Source $sourceWorker -Destination $script:PinnedWorker
    $logsDir = Join-Path $script:RunDir 'logs'
    $stdoutPath = Join-Path $logsDir 'host.stdout.log'
    $stderrPath = Join-Path $logsDir 'host.stderr.log'
    $csvPath = Join-Path $script:RunDir 'samples.csv'
    $eventsPath = Join-Path $script:RunDir 'events.ndjson'
    $manifestPath = Join-Path $script:RunDir 'manifest.json'
    $script:Events = [System.IO.StreamWriter]::new($eventsPath, $false, $script:Utf8NoBom)
    $script:Events.AutoFlush = $true
    $script:Csv = [System.IO.StreamWriter]::new($csvPath, $false, $script:Utf8NoBom)
    $script:Csv.AutoFlush = $true
    $script:Csv.WriteLine(($script:CsvHeader -join ','))
    $startedUtc = Get-UtcNowText
    $manifest = [ordered]@{
        schemaVersion = 1
        kind = 'runba-windows-soak-manifest'
        task = 'P22s'
        runId = $runId
        startedUtc = $startedUtc
        requiredSoakSeconds = $script:RequiredSoakSeconds
        requestedDurationSeconds = $DurationSeconds
        sampleIntervalSeconds = $SampleIntervalSeconds
        warmupSeconds = $WarmupSeconds
        startupTimeoutSeconds = $StartupTimeoutSeconds
        quitTimeoutSeconds = $QuitTimeoutSeconds
        allowShortRun = [bool]$AllowShortRun
        profile = $ProfileName
        shortcut = $Shortcut
        privateDesktop = $script:DesktopName
        currentDesktopBefore = $script:DesktopBefore
        isolatedRoot = Join-Path $script:RunDir 'isolated-root'
        runDirectory = $script:RunDir
        sourceRunba = $sourceRunba
        sourceWorker = $sourceWorker
        sourceRunbaSha256 = $script:PinnedRunbaInfo.sourceSha256
        sourceWorkerSha256 = $script:PinnedWorkerInfo.sourceSha256
        pinnedRunba = $script:PinnedRunba
        pinnedWorker = $script:PinnedWorker
        pinnedRunbaSha256 = $script:PinnedRunbaInfo.pinnedSha256Before
        pinnedWorkerSha256 = $script:PinnedWorkerInfo.pinnedSha256Before
        environment = $script:Environment
    }
    $script:Manifest = $manifest
    Write-JsonFile -Path $manifestPath -Value $manifest
    Write-Event -Kind 'manifest' -Data @{ runId = $runId; profile = $ProfileName; desktop = $script:DesktopName; isolatedRoot = $manifest.isolatedRoot }

    $hostArgs = @(
        'start',
        '--profile', $ProfileName,
        '--shortcut', $Shortcut,
        '--hidden',
        '--isolated-root', (Join-Path $script:RunDir 'isolated-root')
    )
    $oldWorkerEnv = [Environment]::GetEnvironmentVariable('RUNBA_SCRIPT_WORKER', 'Process')
    $oldIsolatedEnv = [Environment]::GetEnvironmentVariable('RUNBA_ISOLATED_ROOT', 'Process')
    try {
        [Environment]::SetEnvironmentVariable('RUNBA_SCRIPT_WORKER', $script:PinnedWorker, 'Process')
        [Environment]::SetEnvironmentVariable('RUNBA_ISOLATED_ROOT', (Join-Path $script:RunDir 'isolated-root'), 'Process')
        $script:HostStartedMonotonic = Get-MonotonicSeconds
        $script:SoakHost = [RunbaSoak.Native]::LaunchOnPrivateDesktop(
            $script:DesktopName,
            $script:PinnedRunba,
            [string[]]$hostArgs,
            $script:RunDir,
            $stdoutPath,
            $stderrPath)
    } finally {
        [Environment]::SetEnvironmentVariable('RUNBA_SCRIPT_WORKER', $oldWorkerEnv, 'Process')
        [Environment]::SetEnvironmentVariable('RUNBA_ISOLATED_ROOT', $oldIsolatedEnv, 'Process')
    }
    Write-Event -Kind 'host-launched' -Data @{ pid = $script:SoakHost.HostPid; desktop = $script:SoakHost.DesktopName; args = $hostArgs; pinnedRunbaSha256 = $script:PinnedRunbaInfo.pinnedSha256Before; pinnedWorkerSha256 = $script:PinnedWorkerInfo.pinnedSha256Before }
    Write-Host "P22s 已启动私有桌面实例：runDir=$($script:RunDir) pid=$($script:SoakHost.HostPid) profile=$ProfileName"

    # 启动就绪轮询：直到 status 指向本 PID/profile，超时或宿主提前退出都记为异常。
    $ready = $false
    $readyDeadline = $script:HostStartedMonotonic + $StartupTimeoutSeconds
    $lastReadyProblem = ''
    while ((Get-MonotonicSeconds) -lt $readyDeadline) {
        if ([RunbaSoak.Native]::InterruptRequested) {
            throw [System.OperationCanceledException]::new('启动阶段收到中断')
        }
        if (-not $script:SoakHost.HostAlive()) {
            $exit = $script:SoakHost.WaitForExit(0)
            Add-Anomaly 'host-exited-during-startup' "宿主在就绪前退出，exitCode=$($exit.ExitCode)"
            break
        }
        $statusResult = Invoke-RunbaClient -Exe $script:PinnedRunba -Arguments @('status', '--profile', $ProfileName) -TimeoutMs 10000 -WorkingDirectory $script:RunDir
        if (-not $statusResult.timedOut -and $statusResult.exitCode -eq 0) {
            try {
                $statusObj = $statusResult.stdout | ConvertFrom-Json -Depth 12
                if (($statusObj.running -eq $true) -and ([uint32]$statusObj.pid -eq [uint32]$script:SoakHost.HostPid) -and ($statusObj.profile -eq $ProfileName)) {
                    $ready = $true
                    break
                }
                $lastReadyProblem = "status 字段未就绪：running=$($statusObj.running) pid=$($statusObj.pid) profile=$($statusObj.profile)"
            } catch {
                $lastReadyProblem = "status JSON 解析失败：$($_.Exception.Message)"
            }
        } else {
            $lastReadyProblem = "status 未成功：timedOut=$($statusResult.timedOut) exitCode=$($statusResult.exitCode) stderr=$($statusResult.stderr.Trim())"
        }
        Start-Sleep -Milliseconds 300
    }
    if (-not $ready -and $script:Anomalies.Count -eq 0) {
        Add-Anomaly 'startup-timeout' "宿主在 $StartupTimeoutSeconds 秒内未就绪：$lastReadyProblem"
    }
    if (-not $ready) {
        throw [System.OperationCanceledException]::new('宿主启动未就绪')
    }
    Write-Event -Kind 'host-ready' -Data @{ elapsedSeconds = [Math]::Round(((Get-MonotonicSeconds) - $script:HostStartedMonotonic), 3); pid = $script:SoakHost.HostPid }

    # 主采样循环：间隔等待可被 Ctrl+C 或宿主提前退出打断；到目标时长后再采一次终态样本。
    $nextSampleMonotonic = $script:HostStartedMonotonic
    $interrupted = $false
    $deadline = $script:HostStartedMonotonic + $DurationSeconds
    $sampleIndex = 0
    while ($true) {
        if ([RunbaSoak.Native]::InterruptRequested) { $interrupted = $true; break }
        if (-not $script:SoakHost.HostAlive()) {
            $exit = $script:SoakHost.WaitForExit(0)
            Add-Anomaly 'host-exited-early' "宿主在常驻期间退出，exitCode=$($exit.ExitCode)"
            break
        }
        $now = Get-MonotonicSeconds
        $finalDue = ($now -ge $deadline) -and ($script:Samples.Count -gt 0)
        $sampleDue = ($script:Samples.Count -eq 0) -or ($now -ge $nextSampleMonotonic) -or $finalDue
        if ($sampleDue) {
            $row = Capture-Sample -Index $sampleIndex
            if ($null -eq $row) { break }
            $sampleIndex += 1
            $nextSampleMonotonic = $now + $SampleIntervalSeconds
            if ($finalDue) { break }
            continue
        }
        $waitTarget = [Math]::Min($nextSampleMonotonic, $deadline)
        $waitState = Wait-UntilOrInterrupt -TargetMonotonic $waitTarget -HostObject $script:SoakHost
        if ($waitState -eq 'interrupted') { $interrupted = $true; break }
        if ($waitState -eq 'exited') {
            $exit = $script:SoakHost.WaitForExit(0)
            Add-Anomaly 'host-exited-early' "宿主在采样间隔内退出，exitCode=$($exit.ExitCode)"
            break
        }
        # 到达 deadline 但尚未命中 sampleDue 时，下一次循环会以 finalDue 采集终态样本。
    }

    $script:HostActiveElapsedSeconds = (Get-MonotonicSeconds) - $script:HostStartedMonotonic
    if ([RunbaSoak.Native]::InterruptRequested) { $interrupted = $true }
    if ($interrupted) {
        $script:Status = 'interrupted'
        $script:Verdict = 'interrupted'
        $script:ErrorMessage = '收到控制台中断信号，不能标记为通过'
        Write-Event -Kind 'interrupted' -Data @{ elapsedSeconds = [Math]::Round($script:HostActiveElapsedSeconds, 3) }
    } elseif ($script:Anomalies.Count -gt 0) {
        $script:Status = 'failed'
        $script:Verdict = 'fail'
        $script:ErrorMessage = '运行期间检测到异常，不能标记为通过'
    } else {
        $durationElapsed = $script:HostActiveElapsedSeconds
        if ($durationElapsed -lt $DurationSeconds) {
            Add-Anomaly 'duration-shortfall' "实际单调耗时 $durationElapsed 秒小于目标 $DurationSeconds 秒"
            $script:Status = 'failed'
            $script:Verdict = 'fail'
            $script:ErrorMessage = '运行时长不足，不能标记为通过'
        } elseif ($DurationSeconds -lt $script:RequiredSoakSeconds) {
            if ($AllowShortRun) {
                $script:Status = 'completed-short-validation'
                $script:Verdict = 'validation-pass'
            } else {
                $script:Status = 'failed'
                $script:Verdict = 'fail'
                $script:ErrorMessage = '时长不足 24 小时，不能标记为通过'
            }
        } else {
            $script:Status = 'completed'
            $script:Verdict = 'pass'
        }
    }
} catch [System.OperationCanceledException] {
    if ($script:HostStartedMonotonic -gt 0 -and $script:HostActiveElapsedSeconds -le 0) {
        $script:HostActiveElapsedSeconds = (Get-MonotonicSeconds) - $script:HostStartedMonotonic
    }
    if ([RunbaSoak.Native]::InterruptRequested) {
        $script:Status = 'interrupted'
        $script:Verdict = 'interrupted'
        $script:ErrorMessage = '启动或运行阶段收到中断信号，不能标记为通过'
    } else {
        $script:Status = 'failed'
        $script:Verdict = 'fail'
        $script:ErrorMessage = $_.Exception.Message
    }
    Write-Event -Kind 'stopped' -Data @{ reason = $script:ErrorMessage }
} catch {
    if ($script:HostStartedMonotonic -gt 0 -and $script:HostActiveElapsedSeconds -le 0) {
        $script:HostActiveElapsedSeconds = (Get-MonotonicSeconds) - $script:HostStartedMonotonic
    }
    Add-Anomaly 'script-exception' $_.Exception.Message
    $script:Status = 'failed'
    $script:Verdict = 'fail'
    $script:ErrorMessage = $_.Exception.Message
} finally {
    # 无论正常、异常还是中断都执行清理；清理异常会追加到同一异常列表并令完整性检查失败。
    try {
        if ($null -eq $script:RunDir) {
            Write-Host "P22s 运行前失败：$($script:ErrorMessage)" -ForegroundColor Red
        } else {
            if ($script:HostStartedMonotonic -gt 0 -and $script:HostActiveElapsedSeconds -le 0) {
                $script:HostActiveElapsedSeconds = (Get-MonotonicSeconds) - $script:HostStartedMonotonic
            }
            $attemptQuit = ($null -ne $script:SoakHost) -and $script:SoakHost.HostAlive()
            $script:Cleanup = Complete-Cleanup -AttemptQuit $attemptQuit
            $finalVerdict = $script:Verdict
            $finalStatus = $script:Status
            $finalError = $script:ErrorMessage
            if ($script:Anomalies.Count -gt 0) {
                if ($finalVerdict -eq 'pass' -or $finalVerdict -eq 'validation-pass') {
                    $finalVerdict = 'fail'
                    $finalStatus = 'failed'
                    $finalError = '退出清理阶段检测到异常，不能标记为通过'
                } elseif ($finalVerdict -ne 'interrupted') {
                    $finalVerdict = 'fail'
                    $finalStatus = 'failed'
                }
            }
            if ([RunbaSoak.Native]::InterruptRequested -and $finalVerdict -ne 'interrupted') {
                $finalVerdict = 'interrupted'
                $finalStatus = 'interrupted'
                $finalError = '清理或报告阶段收到中断信号，不能标记为通过'
            }
            if ($null -ne $script:Events) {
                try {
                    $script:Events.Dispose()
                } catch { }
                $script:Events = $null
            }
            if ($null -ne $script:Csv) {
                try {
                    $script:Csv.Dispose()
                } catch { }
                $script:Csv = $null
            }
            $report = Write-FinalReport -Verdict $finalVerdict -Status $finalStatus -Cleanup $script:Cleanup -Environment $script:Environment -Manifest $script:Manifest -ErrorMessage $finalError
            Write-Host ("P22s 结论：verdict={0} pass={1} validationPass={2} 实际单调耗时={3}s 报告={4}" -f $report.verdict, $report.pass, $report.validationPass, $report.actualMonotonicSeconds, (Join-Path $script:RunDir 'report.json'))
            if ($report.pass) { $script:ExitCode = 0 }
            elseif ($report.validationPass) { $script:ExitCode = 0 }
            elseif ($finalVerdict -eq 'interrupted') { $script:ExitCode = 130 }
            else { $script:ExitCode = 1 }
        }
    } catch {
        if ($null -ne $script:Events) { try { $script:Events.Dispose() } catch { } }
        if ($null -ne $script:Csv) { try { $script:Csv.Dispose() } catch { } }
        Write-Host "P22s 清理/报告阶段异常：$($_.Exception.Message)" -ForegroundColor Red
        $script:ExitCode = 1
    }
}
exit $script:ExitCode
