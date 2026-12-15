# @author kongweiguang
# P25 成品验收 Win32 辅助层（PowerShell 7）。
# 只负责私有桌面、Job、自有进程句柄、窗口枚举、消息投递、截图与原生文件对话框填写；
# 不调用 SwitchDesktop/SetThreadDesktop/SetInput，不读取剪贴板、注册表、凭据或生产目录。

$script:RunbaP25NativeSource = @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.IO;
using System.IO.Compression;
using System.Runtime.InteropServices;
using System.Text;

namespace RunbaP25
{
    /// <summary>
    /// 集中声明本工具使用的 Win32 P/Invoke，便于审计系统调用边界。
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
        internal const uint WM_MOUSEMOVE = 0x0200;
        internal const uint WM_LBUTTONDOWN = 0x0201;
        internal const uint WM_LBUTTONUP = 0x0202;
        internal const uint WM_RBUTTONDOWN = 0x0204;
        internal const uint WM_RBUTTONUP = 0x0205;
        internal const uint WM_KEYDOWN = 0x0100;
        internal const uint WM_KEYUP = 0x0101;
        internal const uint WM_CHAR = 0x0102;
        internal const uint WM_SETTEXT = 0x000C;
        internal const uint WM_COMMAND = 0x0111;
        internal const uint BM_CLICK = 0x00F5;
        internal const uint SRCCOPY = 0x00CC0020;
        internal const uint CAPTUREBLT = 0x40000000;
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

        [StructLayout(LayoutKind.Sequential)]
        internal struct POINT
        {
            public int X;
            public int Y;
        }

        [StructLayout(LayoutKind.Sequential)]
        internal struct BITMAPINFOHEADER
        {
            public uint biSize;
            public int biWidth;
            public int biHeight;
            public ushort biPlanes;
            public ushort biBitCount;
            public uint biCompression;
            public uint biSizeImage;
            public int biXPelsPerMeter;
            public int biYPelsPerMeter;
            public uint biClrUsed;
            public uint biClrImportant;
        }

        internal delegate bool ConsoleCtrlDelegate(uint ctrlType);
        internal delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

        [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        internal static extern IntPtr CreateDesktopW(string lpszDesktop, IntPtr lpszDevice, IntPtr pDevmode, uint dwFlags, uint dwDesiredAccess, IntPtr lpsa);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool CloseDesktop(IntPtr hDesktop);

        [DllImport("user32.dll")]
        internal static extern IntPtr GetThreadDesktop(uint dwThreadId);

        [DllImport("user32.dll")]
        internal static extern IntPtr GetProcessWindowStation();

        [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool GetUserObjectInformationW(IntPtr hObj, int nIndex, IntPtr pvInfo, uint nLength, out uint lpnLengthNeeded);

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
        internal static extern bool SetInformationJobObject(IntPtr hJob, int infoClass, ref JOBOBJECT_EXTENDED_LIMIT_INFORMATION info, uint length);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool QueryInformationJobObject(IntPtr hJob, int infoClass, IntPtr info, uint length, out uint returnLength);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool TerminateJobObject(IntPtr hJob, uint uExitCode);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool CreateProcessW(string lpApplicationName, StringBuilder lpCommandLine, IntPtr lpProcessAttributes, IntPtr lpThreadAttributes, [MarshalAs(UnmanagedType.Bool)] bool bInheritHandles, uint dwCreationFlags, IntPtr lpEnvironment, string lpCurrentDirectory, ref STARTUPINFOW lpStartupInfo, out PROCESS_INFORMATION lpProcessInformation);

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
        internal static extern IntPtr CreateFileW(string lpFileName, uint dwDesiredAccess, uint dwShareMode, ref SECURITY_ATTRIBUTES lpSecurityAttributes, uint dwCreationDisposition, uint dwFlagsAndAttributes, IntPtr hTemplateFile);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool SetConsoleCtrlHandler(ConsoleCtrlDelegate handler, bool add);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool EnumDesktopWindows(IntPtr hDesktop, EnumWindowsProc lpfn, IntPtr lParam);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool EnumChildWindows(IntPtr hWndParent, EnumWindowsProc lpfn, IntPtr lParam);

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool IsWindowVisible(IntPtr hWnd);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool GetClientRect(IntPtr hWnd, out RECT lpRect);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool ClientToScreen(IntPtr hWnd, ref POINT lpPoint);

        [DllImport("user32.dll")]
        internal static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        internal static extern int GetWindowTextW(IntPtr hWnd, StringBuilder lpString, int nMaxCount);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        internal static extern int GetClassNameW(IntPtr hWnd, StringBuilder lpClassName, int nMaxCount);

        [DllImport("user32.dll")]
        internal static extern uint GetDpiForWindow(IntPtr hWnd);

        [DllImport("user32.dll")]
        internal static extern int GetDlgCtrlID(IntPtr hWnd);

        [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool PostMessageW(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);

        [DllImport("user32.dll", EntryPoint = "SendMessageW", CharSet = CharSet.Unicode, SetLastError = true)]
        internal static extern IntPtr SendMessageText(IntPtr hWnd, uint Msg, IntPtr wParam, string lParam);

        [DllImport("user32.dll", EntryPoint = "SendMessageW", SetLastError = true)]
        internal static extern IntPtr SendMessageRaw(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);

        [DllImport("user32.dll", SetLastError = true)]
        internal static extern IntPtr GetWindowDC(IntPtr hWnd);

        [DllImport("user32.dll", SetLastError = true)]
        internal static extern int ReleaseDC(IntPtr hWnd, IntPtr hDC);

        [DllImport("gdi32.dll", SetLastError = true)]
        internal static extern IntPtr CreateCompatibleDC(IntPtr hdc);

        [DllImport("gdi32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool DeleteDC(IntPtr hdc);

        [DllImport("gdi32.dll", SetLastError = true)]
        internal static extern IntPtr CreateDIBSection(IntPtr hdc, ref BITMAPINFOHEADER pbmi, uint usage, out IntPtr ppvBits, IntPtr hSection, uint offset);

        [DllImport("gdi32.dll", SetLastError = true)]
        internal static extern IntPtr SelectObject(IntPtr hdc, IntPtr h);

        [DllImport("gdi32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool DeleteObject(IntPtr ho);

        [DllImport("gdi32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool BitBlt(IntPtr hdcDest, int x, int y, int w, int h, IntPtr hdcSrc, int sx, int sy, uint rop);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool PrintWindow(IntPtr hwnd, IntPtr hdcBlt, uint nFlags);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    }

    /// <summary>私有桌面中的顶层窗口摘要；坐标均为物理像素，Scale 为 DPI/96。</summary>
    public sealed class WindowInfo
    {
        public long Hwnd;
        public uint Pid;
        public bool Visible;
        public string Title;
        public string ClassName;
        public int X;
        public int Y;
        public int Width;
        public int Height;
        public int ClientX;
        public int ClientY;
        public int ClientWidth;
        internal int ClientHeightPublic;
        public int ClientHeight { get { return ClientHeightPublic; } set { ClientHeightPublic = value; } }
        public uint Dpi;
        public double Scale;
    }

    /// <summary>有界等待自有进程退出的结果，区分超时与真实退出码。</summary>
    public sealed class ExitResult
    {
        public bool Exited;
        public uint ExitCode;
    }

    /// <summary>关闭自有进程句柄与 Job 句柄的结果。</summary>
    public sealed class CloseResult
    {
        public bool ProcessHandleClosed;
        public bool JobHandleClosed;
        public bool AllClosed;
    }

    /// <summary>截图结果与粗略内容统计，供脚本判断是否捕获到空白帧。</summary>
    public sealed class CaptureResult
    {
        public bool Ok;
        public string Error;
        public int Width;
        public int Height;
        public int UniqueColors;
        public double ContentRatio;
        public string Method;
    }

    /// <summary>
    /// 私有桌面句柄包装：只保存本次 CreateDesktopW 的桌面，绝不切换当前线程桌面。
    /// </summary>
    public sealed class PrivateDesktop
    {
        private static readonly NativeMethods.EnumWindowsProc s_enumCallback = OnEnumWindow;
        private static List<WindowInfo> s_enumResults = new List<WindowInfo>();
        private static uint s_enumPid;
        private static bool s_visibleOnly;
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

        /// <summary>枚举本私有桌面内属于指定进程的顶层窗口；只访问本次创建的桌面句柄。</summary>
        public WindowInfo[] GetWindows(uint filterPid, bool visibleOnly)
        {
            if (_closed || _handle == IntPtr.Zero) return new WindowInfo[0];
            s_enumPid = filterPid;
            s_visibleOnly = visibleOnly;
            s_enumResults = new List<WindowInfo>();
            NativeMethods.EnumDesktopWindows(_handle, s_enumCallback, IntPtr.Zero);
            return s_enumResults.ToArray();
        }

        /// <summary>EnumDesktopWindows 回调：采集窗口矩形、客户区、标题、类名与 DPI。</summary>
        private static bool OnEnumWindow(IntPtr hWnd, IntPtr lParam)
        {
            bool visible = NativeMethods.IsWindowVisible(hWnd);
            if (s_visibleOnly && !visible) return true;
            uint pid;
            NativeMethods.GetWindowThreadProcessId(hWnd, out pid);
            if (s_enumPid != 0 && pid != s_enumPid) return true;
            NativeMethods.RECT rect;
            if (!NativeMethods.GetWindowRect(hWnd, out rect)) return true;
            NativeMethods.RECT client;
            NativeMethods.GetClientRect(hWnd, out client);
            NativeMethods.POINT origin = new NativeMethods.POINT();
            NativeMethods.ClientToScreen(hWnd, ref origin);
            StringBuilder title = new StringBuilder(512);
            NativeMethods.GetWindowTextW(hWnd, title, title.Capacity);
            StringBuilder cls = new StringBuilder(256);
            NativeMethods.GetClassNameW(hWnd, cls, cls.Capacity);
            uint dpi = 96;
            try { dpi = NativeMethods.GetDpiForWindow(hWnd); } catch { dpi = 96; }
            if (dpi == 0) dpi = 96;
            WindowInfo info = new WindowInfo();
            info.Hwnd = hWnd.ToInt64();
            info.Pid = pid;
            info.Visible = visible;
            info.Title = title.ToString();
            info.ClassName = cls.ToString();
            info.X = rect.Left;
            info.Y = rect.Top;
            info.Width = rect.Right - rect.Left;
            info.Height = rect.Bottom - rect.Top;
            info.ClientX = origin.X;
            info.ClientY = origin.Y;
            info.ClientWidth = client.Right - client.Left;
            info.ClientHeight = client.Bottom - client.Top;
            info.Dpi = dpi;
            info.Scale = dpi / 96.0;
            s_enumResults.Add(info);
            return true;
        }

        /// <summary>关闭私有桌面句柄；幂等并如实返回 Win32 结果。</summary>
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
    /// 本脚本创建的宿主/客户端进程包装：拥有独立 Job Object 与进程句柄，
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

        /// <summary>读取本 Job 当前活动 PID 列表，用于确认退出后没有遗留子进程。</summary>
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
                    bool ok = NativeMethods.QueryInformationJobObject(_job, NativeMethods.JobObjectBasicProcessIdList, buffer, (uint)size, out returned);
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

        /// <summary>只终止本进程所属 Job 的兜底路径，绝不触及其他桌面的进程。</summary>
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
        private static bool s_dpiAwarenessApplied;
        private static readonly NativeMethods.ConsoleCtrlDelegate s_ctrlHandler = OnConsoleCtrl;

        /// <summary>
        /// 将验收进程设为 Per-Monitor DPI Aware V2，使 GetWindowRect/GetClientRect/PrintWindow
        /// 统一使用物理像素；否则 150% 缩放下 DPI 虚拟化会把 1200px 窗口报成 800px，截图被裁且
        /// 鼠标坐标按 1.5 倍换算后落到窗口外。
        /// </summary>
        public static void EnableDpiAwareness()
        {
            if (s_dpiAwarenessApplied) return;
            try { NativeMethods.SetProcessDpiAwarenessContext(new IntPtr(-4)); } catch { }
            s_dpiAwarenessApplied = true;
        }
        private static bool s_handlerInstalled;
        private static readonly uint[] s_crcTable = BuildCrcTable();

        /// <summary>拦截 Ctrl+C/Ctrl+Break，以便脚本安全检查点完成清理并写出报告。</summary>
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
            IntPtr desktop = NativeMethods.CreateDesktopW(desktopName, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero);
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
        /// 在指定私有桌面创建进程：先挂起创建，加入独立 Job 后再恢复，
        /// 保证后续子进程从创建起点就在可控 Job 内；输出重定向到独立日志文件。
        /// </summary>
        public static HostProcess LaunchOnDesktop(string desktopName, string exePath, string[] arguments, string workingDirectory, string stdoutPath, string stderrPath)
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
                if (job == IntPtr.Zero) throw new Exception("CreateJobObjectW 失败");
                NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION limit = new NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION();
                limit.BasicLimitInformation.LimitFlags = NativeMethods.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if (!NativeMethods.SetInformationJobObject(job, NativeMethods.JobObjectExtendedLimitInformation, ref limit, (uint)Marshal.SizeOf(typeof(NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION))))
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("SetInformationJobObject 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message);
                }
                NativeMethods.SECURITY_ATTRIBUTES sa = new NativeMethods.SECURITY_ATTRIBUTES();
                sa.nLength = Marshal.SizeOf(typeof(NativeMethods.SECURITY_ATTRIBUTES));
                sa.lpSecurityDescriptor = IntPtr.Zero;
                sa.bInheritHandle = 1;
                uint share = NativeMethods.FILE_SHARE_READ | NativeMethods.FILE_SHARE_WRITE;
                stdinHandle = NativeMethods.CreateFileW("NUL", NativeMethods.GENERIC_READ, share, ref sa, NativeMethods.OPEN_EXISTING, NativeMethods.FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
                stdoutHandle = NativeMethods.CreateFileW(stdoutPath, NativeMethods.GENERIC_WRITE, share, ref sa, NativeMethods.CREATE_ALWAYS, NativeMethods.FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
                stderrHandle = NativeMethods.CreateFileW(stderrPath, NativeMethods.GENERIC_WRITE, share, ref sa, NativeMethods.CREATE_ALWAYS, NativeMethods.FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
                if (stdinHandle == NativeMethods.InvalidHandleValue || stdoutHandle == NativeMethods.InvalidHandleValue || stderrHandle == NativeMethods.InvalidHandleValue)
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
                bool created = NativeMethods.CreateProcessW(exePath, commandLine, IntPtr.Zero, IntPtr.Zero, true, NativeMethods.CREATE_SUSPENDED | NativeMethods.CREATE_NO_WINDOW, IntPtr.Zero, workingDirectory, ref startup, out info);
                if (!created)
                {
                    int error = Marshal.GetLastWin32Error();
                    throw new Exception("CreateProcessW 失败（Win32 " + error + "）：" + new System.ComponentModel.Win32Exception(error).Message + "；exe=" + exePath);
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

        /// <summary>向指定窗口投递一次物理坐标左/右键点击；不移动真实光标也不切换桌面。</summary>
        public static void PostMouseClick(IntPtr hwnd, int x, int y, bool rightButton)
        {
            IntPtr lparam = (IntPtr)(((y & 0xFFFF) << 16) | (x & 0xFFFF));
            NativeMethods.PostMessageW(hwnd, NativeMethods.WM_MOUSEMOVE, IntPtr.Zero, lparam);
            ThreadSleep(20);
            NativeMethods.PostMessageW(hwnd, rightButton ? NativeMethods.WM_RBUTTONDOWN : NativeMethods.WM_LBUTTONDOWN, (IntPtr)(rightButton ? 2 : 1), lparam);
            ThreadSleep(30);
            // GPUI 用抬起坐标计算命中项，抬起 lParam 必须与按下坐标一致，不能用 (0,0)。
            NativeMethods.PostMessageW(hwnd, rightButton ? NativeMethods.WM_RBUTTONUP : NativeMethods.WM_LBUTTONUP, IntPtr.Zero, lparam);
        }

        /// <summary>向指定窗口投递虚拟键按下/抬起；只用于无修饰键的导航键。</summary>
        public static void PostKey(IntPtr hwnd, int vk)
        {
            IntPtr down = new IntPtr(1);
            IntPtr up = new IntPtr(unchecked((int)0xC0000001));
            NativeMethods.PostMessageW(hwnd, NativeMethods.WM_KEYDOWN, (IntPtr)vk, down);
            ThreadSleep(25);
            NativeMethods.PostMessageW(hwnd, NativeMethods.WM_KEYUP, (IntPtr)vk, up);
        }

        /// <summary>向指定窗口逐 UTF-16 单元投递 WM_CHAR，避免走真实键盘输入。</summary>
        public static void PostChars(IntPtr hwnd, string text)
        {
            if (text == null) return;
            foreach (char ch in text)
            {
                NativeMethods.PostMessageW(hwnd, NativeMethods.WM_CHAR, (IntPtr)(int)ch, new IntPtr(1));
                ThreadSleep(8);
            }
        }

        private static void ThreadSleep(int ms)
        {
            System.Threading.Thread.Sleep(ms);
        }

        private static int ScoreDialogWindow(WindowInfo window)
        {
            int score = 0;
            if (window.ClassName == "#32770") score += 10;
            if (window.Title != null && (window.Title.Contains("选择") || window.Title.Contains("打开") || window.Title.Contains("Open"))) score += 5;
            return score;
        }

        private static WindowInfo FindDialogCandidate(PrivateDesktop desktop, uint pid, bool requireStrongScore)
        {
            WindowInfo target = null;
            int bestScore = -1;
            foreach (WindowInfo window in desktop.GetWindows(pid, true))
            {
                int score = ScoreDialogWindow(window);
                if (requireStrongScore && score < 5) continue;
                if (score > bestScore) { bestScore = score; target = window; }
            }
            return target;
        }

        /// <summary>
        /// 写入最小合法 Windows .lnk（LinkInfo Unicode 目标与参数），供 P07 隔离应用目录发现；
        /// 不调用 Shell，也不写用户桌面或开始菜单。
        /// </summary>
        public static string WriteLnk(string directory, string stem, string target, string arguments)
        {
            uint flags = 0x0002u | 0x0080u | 0x0020u; // HAS_LINK_INFO | IS_UNICODE | HAS_ARGUMENTS
            byte[] header = new byte[0x4C];
            WriteU32(header, 0, 0x4Cu);
            byte[] clsid = new byte[] { 0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46 };
            Array.Copy(clsid, 0, header, 4, clsid.Length);
            WriteU32(header, 20, flags);
            // 与 crates/app-index test_support::build_lnk 保持同一最小 LinkInfo 布局：
            // 0x24 Unicode 头、LocalBasePath 从 0x24 开始、Suffix 为空 UTF-16 串；P07 解析器
            // 已用该布局做单元测试，避免为无 IDList 的最小快捷方式引入未验证的 Shell 字段。
            byte[] targetData = Encoding.Unicode.GetBytes(target + "\0");
            uint suffixOffset = (uint)(0x24 + targetData.Length);
            byte[] info = new byte[0x24 + targetData.Length + 2];
            WriteU32(info, 0, (uint)info.Length);
            WriteU32(info, 4, 0x24u);
            WriteU32(info, 8, 1u);
            WriteU32(info, 16, 0x24u);
            WriteU32(info, 24, suffixOffset);
            WriteU32(info, 28, 0x24u);
            WriteU32(info, 32, suffixOffset);
            Array.Copy(targetData, 0, info, 0x24, targetData.Length);
            byte[] strings = BuildUnicodeString(arguments);
            byte[] bytes = new byte[header.Length + info.Length + strings.Length];
            Array.Copy(header, 0, bytes, 0, header.Length);
            Array.Copy(info, 0, bytes, header.Length, info.Length);
            Array.Copy(strings, 0, bytes, header.Length + info.Length, strings.Length);
            Directory.CreateDirectory(directory);
            string path = Path.Combine(directory, stem + ".lnk");
            File.WriteAllBytes(path, bytes);
            return path;
        }

        private static byte[] BuildUnicodeString(string value)
        {
            string text = value ?? "";
            ushort count = (ushort)text.Length;
            byte[] bytes = new byte[2 + count * 2];
            bytes[0] = (byte)(count & 0xFF);
            bytes[1] = (byte)(count >> 8);
            byte[] units = Encoding.Unicode.GetBytes(text);
            Array.Copy(units, 0, bytes, 2, units.Length);
            return bytes;
        }

        private static void WriteU32(byte[] buffer, int offset, uint value)
        {
            buffer[offset] = (byte)(value & 0xFF);
            buffer[offset + 1] = (byte)((value >> 8) & 0xFF);
            buffer[offset + 2] = (byte)((value >> 16) & 0xFF);
            buffer[offset + 3] = (byte)((value >> 24) & 0xFF);
        }

        /// <summary>
        /// 从私有桌面捕获窗口到 PNG：先尝试 PrintWindow(PW_RENDERFULLCONTENT)，
        /// 再尝试普通 PrintWindow 与窗口 DC BitBlt，选取非空白像素最多的一次；
        /// 仅读取指定窗口句柄，不抓取用户桌面。返回统计供脚本判断是否空白。
        /// </summary>
        public static CaptureResult CaptureWindowToPng(IntPtr hwnd, string path)
        {
            CaptureResult result = new CaptureResult();
            NativeMethods.RECT rect;
            if (!NativeMethods.GetWindowRect(hwnd, out rect))
            {
                result.Error = "GetWindowRect 失败";
                return result;
            }
            int width = rect.Right - rect.Left;
            int height = rect.Bottom - rect.Top;
            if (width <= 0 || height <= 0)
            {
                result.Error = "窗口矩形为空：" + width + "x" + height;
                return result;
            }
            IntPtr screenDc = IntPtr.Zero;
            IntPtr memDc = IntPtr.Zero;
            IntPtr dib = IntPtr.Zero;
            IntPtr oldObject = IntPtr.Zero;
            IntPtr bits = IntPtr.Zero;
            try
            {
                screenDc = NativeMethods.GetWindowDC(hwnd);
                memDc = NativeMethods.CreateCompatibleDC(screenDc);
                NativeMethods.BITMAPINFOHEADER bmi = new NativeMethods.BITMAPINFOHEADER();
                bmi.biSize = (uint)Marshal.SizeOf(typeof(NativeMethods.BITMAPINFOHEADER));
                bmi.biWidth = width;
                bmi.biHeight = -height;
                bmi.biPlanes = 1;
                bmi.biBitCount = 32;
                bmi.biCompression = 0;
                dib = NativeMethods.CreateDIBSection(memDc, ref bmi, 0, out bits, IntPtr.Zero, 0);
                if (dib == IntPtr.Zero || bits == IntPtr.Zero)
                {
                    result.Error = "CreateDIBSection 失败";
                    return result;
                }
                oldObject = NativeMethods.SelectObject(memDc, dib);
                byte[] best = null;
                CaptureResult bestStats = null;
                string[] methods = new string[] { "PrintWindowFull", "PrintWindow", "BitBlt" };
                for (int attempt = 0; attempt < methods.Length; attempt++)
                {
                    ZeroMemory(bits, width * height * 4);
                    bool ok = false;
                    if (attempt == 0) ok = NativeMethods.PrintWindow(hwnd, memDc, 2);
                    else if (attempt == 1) ok = NativeMethods.PrintWindow(hwnd, memDc, 0);
                    else
                    {
                        IntPtr windowDc = NativeMethods.GetWindowDC(hwnd);
                        if (windowDc != IntPtr.Zero)
                        {
                            ok = NativeMethods.BitBlt(memDc, 0, 0, width, height, windowDc, 0, 0, NativeMethods.SRCCOPY | NativeMethods.CAPTUREBLT);
                            NativeMethods.ReleaseDC(hwnd, windowDc);
                        }
                    }
                    if (!ok) continue;
                    byte[] pixels = new byte[width * height * 4];
                    Marshal.Copy(bits, pixels, 0, pixels.Length);
                    CaptureResult stats = AnalyzePixels(pixels, width, height);
                    if (bestStats == null || stats.UniqueColors > bestStats.UniqueColors || stats.ContentRatio > bestStats.ContentRatio)
                    {
                        best = pixels;
                        bestStats = stats;
                        bestStats.Method = methods[attempt];
                    }
                    if (stats.ContentRatio >= 0.01 && stats.UniqueColors >= 16) break;
                }
                if (best == null || bestStats == null)
                {
                    result.Error = "PrintWindow 与 BitBlt 均失败";
                    return result;
                }
                byte[] png = EncodePng(best, width, height);
                string parent = Path.GetDirectoryName(path);
                if (!string.IsNullOrEmpty(parent)) Directory.CreateDirectory(parent);
                File.WriteAllBytes(path, png);
                result.Ok = true;
                result.Width = width;
                result.Height = height;
                result.UniqueColors = bestStats.UniqueColors;
                result.ContentRatio = bestStats.ContentRatio;
                result.Method = bestStats.Method;
                result.Error = "";
                return result;
            }
            catch (Exception error)
            {
                result.Error = error.Message;
                return result;
            }
            finally
            {
                if (oldObject != IntPtr.Zero && memDc != IntPtr.Zero) NativeMethods.SelectObject(memDc, oldObject);
                if (dib != IntPtr.Zero) NativeMethods.DeleteObject(dib);
                if (memDc != IntPtr.Zero) NativeMethods.DeleteDC(memDc);
                if (screenDc != IntPtr.Zero) NativeMethods.ReleaseDC(hwnd, screenDc);
            }
        }

        private static void ZeroMemory(IntPtr pointer, int length)
        {
            byte[] zeros = new byte[Math.Min(length, 65536)];
            int offset = 0;
            while (offset < length)
            {
                int count = Math.Min(zeros.Length, length - offset);
                Marshal.Copy(zeros, 0, IntPtr.Add(pointer, offset), count);
                offset += count;
            }
        }

        /// <summary>按抽样像素统计主色占比与颜色数，区分真实界面帧与 DComp 空白帧。</summary>
        private static CaptureResult AnalyzePixels(byte[] pixels, int width, int height)
        {
            int stepX = Math.Max(1, width / 200);
            int stepY = Math.Max(1, height / 160);
            Dictionary<int, int> histogram = new Dictionary<int, int>();
            int total = 0;
            for (int y = 0; y < height; y += stepY)
            {
                for (int x = 0; x < width; x += stepX)
                {
                    int index = (y * width + x) * 4;
                    int key = (pixels[index + 2] << 16) | (pixels[index + 1] << 8) | pixels[index];
                    int count;
                    histogram.TryGetValue(key, out count);
                    histogram[key] = count + 1;
                    total++;
                }
            }
            int maxCount = 0;
            foreach (KeyValuePair<int, int> item in histogram)
            {
                if (item.Value > maxCount) maxCount = item.Value;
            }
            CaptureResult stats = new CaptureResult();
            stats.UniqueColors = histogram.Count;
            stats.ContentRatio = total == 0 ? 0.0 : Math.Max(0.0, 1.0 - ((double)maxCount / total));
            return stats;
        }

        private static byte[] EncodePng(byte[] bgra, int width, int height)
        {
            byte[] raw = new byte[(width * 3 + 1) * height];
            int rawOffset = 0;
            for (int y = 0; y < height; y++)
            {
                raw[rawOffset++] = 0; // 过滤类型 0：None
                int rowOffset = y * width * 4;
                for (int x = 0; x < width; x++)
                {
                    int index = rowOffset + x * 4;
                    raw[rawOffset++] = bgra[index + 2];
                    raw[rawOffset++] = bgra[index + 1];
                    raw[rawOffset++] = bgra[index];
                }
            }
            byte[] compressed;
            using (MemoryStream output = new MemoryStream())
            {
                output.WriteByte(0x78);
                output.WriteByte(0x01);
                using (DeflateStream deflate = new DeflateStream(output, CompressionLevel.Fastest, true))
                {
                    deflate.Write(raw, 0, raw.Length);
                }
                uint adler = Adler32(raw);
                output.WriteByte((byte)((adler >> 24) & 0xFF));
                output.WriteByte((byte)((adler >> 16) & 0xFF));
                output.WriteByte((byte)((adler >> 8) & 0xFF));
                output.WriteByte((byte)(adler & 0xFF));
                compressed = output.ToArray();
            }
            using (MemoryStream png = new MemoryStream())
            {
                png.Write(new byte[] { 0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A }, 0, 8);
                byte[] ihdr = new byte[13];
                WriteBigEndian(ihdr, 0, (uint)width);
                WriteBigEndian(ihdr, 4, (uint)height);
                ihdr[8] = 8;
                ihdr[9] = 2;
                WriteChunk(png, "IHDR", ihdr);
                WriteChunk(png, "IDAT", compressed);
                WriteChunk(png, "IEND", new byte[0]);
                return png.ToArray();
            }
        }

        private static void WriteBigEndian(byte[] buffer, int offset, uint value)
        {
            buffer[offset] = (byte)((value >> 24) & 0xFF);
            buffer[offset + 1] = (byte)((value >> 16) & 0xFF);
            buffer[offset + 2] = (byte)((value >> 8) & 0xFF);
            buffer[offset + 3] = (byte)(value & 0xFF);
        }

        private static void WriteChunk(MemoryStream output, string type, byte[] data)
        {
            byte[] length = new byte[4];
            WriteBigEndian(length, 0, (uint)data.Length);
            output.Write(length, 0, 4);
            byte[] typeBytes = Encoding.ASCII.GetBytes(type);
            output.Write(typeBytes, 0, typeBytes.Length);
            output.Write(data, 0, data.Length);
            uint crc = Crc32(typeBytes, data);
            byte[] crcBytes = new byte[4];
            WriteBigEndian(crcBytes, 0, crc);
            output.Write(crcBytes, 0, 4);
        }

        private static uint Adler32(byte[] data)
        {
            uint a = 1;
            uint b = 0;
            for (int i = 0; i < data.Length; i++)
            {
                a = (a + data[i]) % 65521;
                b = (b + a) % 65521;
            }
            return (b << 16) | a;
        }

        private static uint[] BuildCrcTable()
        {
            uint[] table = new uint[256];
            for (uint i = 0; i < 256; i++)
            {
                uint c = i;
                for (int k = 0; k < 8; k++)
                {
                    c = (c & 1) != 0 ? 0xEDB88320u ^ (c >> 1) : c >> 1;
                }
                table[i] = c;
            }
            return table;
        }

        private static uint Crc32(byte[] first, byte[] second)
        {
            uint crc = 0xFFFFFFFFu;
            for (int i = 0; i < first.Length; i++) crc = s_crcTable[(crc ^ first[i]) & 0xFF] ^ (crc >> 8);
            for (int i = 0; i < second.Length; i++) crc = s_crcTable[(crc ^ second[i]) & 0xFF] ^ (crc >> 8);
            return crc ^ 0xFFFFFFFFu;
        }

        private static string GetWindowClass(IntPtr hwnd)
        {
            StringBuilder cls = new StringBuilder(256);
            NativeMethods.GetClassNameW(hwnd, cls, cls.Capacity);
            return cls.ToString();
        }

        /// <summary>
        /// 判断私有桌面当前是否存在可见原生编辑对话框，用于等待文件选择器关闭；
        /// GPUI 自绘窗口没有原生 Edit 子控件，因此不会误判插件中心/启动器。
        /// </summary>
        public static bool HasVisibleEditDialog(PrivateDesktop desktop)
        {
            WindowInfo[] windows = desktop.GetWindows(0, true);
            foreach (WindowInfo window in windows)
            {
                if (window.ClassName == "#32770" || (window.Title != null && (window.Title.Contains("选择") || window.Title.Contains("打开") || window.Title.Contains("Open")))) return true;
                List<IntPtr> children = new List<IntPtr>();
                IntPtr hwnd = new IntPtr(window.Hwnd);
                NativeMethods.EnumChildWindows(hwnd, delegate(IntPtr child, IntPtr lParam) { children.Add(child); return true; }, IntPtr.Zero);
                foreach (IntPtr child in children)
                {
                    if (!NativeMethods.IsWindowVisible(child)) continue;
                    if (GetWindowClass(child).IndexOf("EDIT", StringComparison.OrdinalIgnoreCase) >= 0) return true;
                }
            }
            return false;
        }

        /// <summary>
        /// 在私有桌面的自有进程（或同一私有桌面上的所有者代理）窗口里寻找原生文件选择框，
        /// 递归枚举子控件填入完整路径并点击打开；只向私有桌面上的窗口发消息。
        /// </summary>
        public static bool TrySubmitFileDialog(PrivateDesktop desktop, uint pid, string fullPath, out string detail)
        {
            detail = "";
            WindowInfo target = FindDialogCandidate(desktop, pid, true);
            if (target == null) target = FindDialogCandidate(desktop, 0, false);
            if (target == null)
            {
                detail = "未找到候选文件对话框窗口";
                return false;
            }
            int bestScore = ScoreDialogWindow(target);
            IntPtr dialog = new IntPtr(target.Hwnd);
            List<IntPtr> children = new List<IntPtr>();
            NativeMethods.EnumChildWindows(dialog, delegate(IntPtr hWnd, IntPtr lParam)
            {
                children.Add(hWnd);
                return true;
            }, IntPtr.Zero);
            IntPtr edit = IntPtr.Zero;
            int bestEditWidth = -1;
            IntPtr button = IntPtr.Zero;
            int bestButtonScore = -1;
            foreach (IntPtr child in children)
            {
                if (!NativeMethods.IsWindowVisible(child)) continue;
                StringBuilder cls = new StringBuilder(256);
                NativeMethods.GetClassNameW(child, cls, cls.Capacity);
                string className = cls.ToString();
                StringBuilder text = new StringBuilder(512);
                NativeMethods.GetWindowTextW(child, text, text.Capacity);
                string title = text.ToString();
                int id = NativeMethods.GetDlgCtrlID(child);
                NativeMethods.RECT rect;
                NativeMethods.GetClientRect(child, out rect);
                int width = rect.Right - rect.Left;
                if (className.IndexOf("EDIT", StringComparison.OrdinalIgnoreCase) >= 0)
                {
                    int score = width + (id == 1148 ? 100000 : 0) + (id == 1001 ? 50000 : 0);
                    if (score > bestEditWidth) { bestEditWidth = score; edit = child; }
                }
                if (className.IndexOf("BUTTON", StringComparison.OrdinalIgnoreCase) >= 0)
                {
                    int score = 0;
                    if (id == 1) score += 100;
                    if (title.Contains("打开") || title.Contains("选择") || title.Equals("Open", StringComparison.OrdinalIgnoreCase) || title.Contains("确定") || title.Equals("OK", StringComparison.OrdinalIgnoreCase)) score += 50;
                    if (score > bestButtonScore) { bestButtonScore = score; button = child; }
                }
            }
            if (edit == IntPtr.Zero)
            {
                detail = "对话框 " + target.Title + " 中未找到可见编辑控件";
                return false;
            }
            if (bestScore < 5 && button == IntPtr.Zero)
            {
                detail = "窗口不匹配文件对话框特征：" + target.Title + " [" + target.ClassName + "]";
                return false;
            }
            IntPtr setResult = NativeMethods.SendMessageText(edit, NativeMethods.WM_SETTEXT, IntPtr.Zero, fullPath);
            int setError = Marshal.GetLastWin32Error();
            ThreadSleep(80);
            if (setResult == IntPtr.Zero)
            {
                detail = "WM_SETTEXT 失败：win32=" + setError + " editClass=" + GetWindowClass(edit) + " dialog=" + target.Title + "[" + target.ClassName + "]";
                return false;
            }
            if (button != IntPtr.Zero)
            {
                NativeMethods.PostMessageW(button, NativeMethods.BM_CLICK, IntPtr.Zero, IntPtr.Zero);
                detail = "已填写路径并点击按钮：" + target.Title + " editClass=" + GetWindowClass(edit);
            }
            else
            {
                NativeMethods.PostMessageW(dialog, NativeMethods.WM_COMMAND, (IntPtr)1, IntPtr.Zero);
                NativeMethods.PostMessageW(edit, NativeMethods.WM_KEYDOWN, (IntPtr)0x0D, new IntPtr(1));
                detail = "已填写路径并投递 IDOK/Enter：" + target.Title;
            }
            return true;
        }
    }
}
'@

# 初始化 C# 辅助类；同一进程重复加载时复用已编译类型。
function Initialize-RunbaNative {
    if (-not ('RunbaP25.Native' -as [type])) {
        Add-Type -TypeDefinition $script:RunbaP25NativeSource -Language CSharp -ErrorAction Stop
    }
    [RunbaP25.Native]::EnableDpiAwareness()
    [RunbaP25.Native]::InstallInterruptHandler()
}
