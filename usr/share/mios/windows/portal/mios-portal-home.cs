// AI-hint: MiOS Portal home launcher (C# 5, compiled on the guest by Register-MiOSPortalHome.ps1 with the inbox .NET Framework csc): the full-trust entry point of the MiOS.PortalHome loose package that Xbox mode (the full screen experience) starts as its gaming home. Reads mios-portal-home.json beside the exe (portal_exe, portal_args, aumid; %VAR% expanded per user), never its own command line; one instance per session (named mutex); focuses a running MiOS Portal (a process whose image is portal_exe) or starts it OUTSIDE the package context (STARTUPINFOEX + PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY = PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_ENABLE_PROCESS_TREE) so the Portal keeps its own profile and AppData, then stays alive without a window until every Portal process has exited, so Xbox mode does not relaunch the home in a loop.
// AI-related: usr/share/mios/windows/portal/Register-MiOSPortalHome.ps1, usr/libexec/mios/win/xbox/render_spec.py (portal_home_config), usr/libexec/mios/mios-portal-winpack, usr/share/mios/mios.toml ([windows.xbox.portal_home])
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Runtime.Serialization;
using System.Runtime.Serialization.Json;
using System.Text;
using System.Threading;

[assembly: System.Reflection.AssemblyTitle("MiOS Portal Home")]
[assembly: System.Reflection.AssemblyProduct("MiOS")]

namespace MiOS.PortalHome
{
    internal static class Program
    {
        private const string ConfigName = "mios-portal-home.json";
        private const int StartGraceMs = 30000;   // Firefox's launcher process exits after starting the browser process
        private const int PollMs = 1000;
        private const uint EXTENDED_STARTUPINFO_PRESENT = 0x00080000;
        private const uint CREATE_UNICODE_ENVIRONMENT = 0x00000400;
        // ProcThreadAttributeValue(ProcThreadAttributeDesktopAppPolicy = 18, Thread = FALSE, Input = TRUE, Additive = FALSE)
        private static readonly IntPtr PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY = new IntPtr(0x00020012);
        private const uint PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_ENABLE_PROCESS_TREE = 0x00000001;
        private const int SW_RESTORE = 9;

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct STARTUPINFO
        {
            public int cb;
            public string lpReserved;
            public string lpDesktop;
            public string lpTitle;
            public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
            public short wShowWindow, cbReserved2;
            public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct STARTUPINFOEX
        {
            public STARTUPINFO StartupInfo;
            public IntPtr lpAttributeList;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct PROCESS_INFORMATION
        {
            public IntPtr hProcess, hThread;
            public int dwProcessId, dwThreadId;
        }

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool InitializeProcThreadAttributeList(IntPtr list, int count, int flags, ref IntPtr size);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool UpdateProcThreadAttribute(IntPtr list, uint flags, IntPtr attribute, IntPtr value,
                                                             IntPtr size, IntPtr previous, IntPtr returnSize);

        [DllImport("kernel32.dll")]
        private static extern void DeleteProcThreadAttributeList(IntPtr list);

        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode, EntryPoint = "CreateProcessW")]
        private static extern bool CreateProcess(string application, StringBuilder commandLine, IntPtr processAttributes,
                                                 IntPtr threadAttributes, bool inheritHandles, uint flags, IntPtr environment,
                                                 string currentDirectory, ref STARTUPINFOEX startupInfo,
                                                 out PROCESS_INFORMATION processInformation);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool CloseHandle(IntPtr handle);

        [DllImport("user32.dll")]
        private static extern bool SetForegroundWindow(IntPtr window);

        [DllImport("user32.dll")]
        private static extern bool ShowWindow(IntPtr window, int command);

        [DllImport("user32.dll")]
        private static extern bool IsIconic(IntPtr window);

        [DataContract]
        private sealed class Config
        {
            [DataMember(Name = "portal_exe", IsRequired = true)] public string Exe;
            [DataMember(Name = "portal_args", IsRequired = true)] public List<string> Args;
            [DataMember(Name = "aumid", IsRequired = true)] public string Aumid;
            [DataMember(Name = "companions", IsRequired = false)] public List<Companion> Companions;
        }

        [DataContract]
        private sealed class Companion
        {
            [DataMember(Name = "aumid", IsRequired = true)] public string Aumid;
            [DataMember(Name = "args", IsRequired = false)] public string Args;
        }

        // The shell's activator for packaged apps: starts an AUMID with arguments, or hands them to its running instance.
        [ComImport, Guid("2e941141-7f97-4756-ba1d-9decde894a3d"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        private interface IApplicationActivationManager
        {
            [PreserveSig]
            int ActivateApplication([MarshalAs(UnmanagedType.LPWStr)] string appUserModelId,
                                    [MarshalAs(UnmanagedType.LPWStr)] string arguments, int options, out uint processId);
            [PreserveSig]
            int ActivateForFile(string appUserModelId, IntPtr itemArray, string verb, out uint processId);
            [PreserveSig]
            int ActivateForProtocol(string appUserModelId, IntPtr itemArray, out uint processId);
        }

        [ComImport, Guid("45BA127D-10A8-46EA-8AB7-56EA9078943C")]
        private class ApplicationActivationManager
        {
        }

        // No args parameter: the launcher never reads its command line (Xbox mode passes activation arguments).
        [STAThread]
        private static int Main()
        {
            Config cfg;
            try
            {
                cfg = Load();
            }
            catch (Exception e)
            {
                Log("config: " + e.Message);
                return 2;
            }
            bool first;
            using (Mutex mutex = new Mutex(true, "Local\\MiOS.PortalHome." + cfg.Aumid.Replace('\\', '_'), out first))
            {
                if (!first)
                {
                    Focus(Portal(cfg.Exe));   // a second activation only brings the Portal forward
                    return 0;
                }
                try
                {
                    List<Process> running = Portal(cfg.Exe);
                    if (running.Count > 0)
                    {
                        Focus(running);
                    }
                    else
                    {
                        Start(cfg);
                    }
                    StartCompanions(cfg);
                    WaitForPortal(cfg.Exe);
                    return 0;
                }
                catch (Exception e)
                {
                    Log("launch: " + e.Message);
                    return 1;
                }
                finally
                {
                    mutex.ReleaseMutex();
                }
            }
        }

        private static Config Load()
        {
            string path = Path.Combine(AppDomain.CurrentDomain.BaseDirectory, ConfigName);
            Config cfg;
            using (FileStream fs = File.OpenRead(path))
            {
                cfg = (Config)new DataContractJsonSerializer(typeof(Config)).ReadObject(fs);
            }
            if (cfg == null || string.IsNullOrEmpty(cfg.Exe) || string.IsNullOrEmpty(cfg.Aumid) || cfg.Args == null)
            {
                throw new InvalidDataException(path + ": portal_exe, aumid and portal_args are required");
            }
            cfg.Exe = Expand(cfg.Exe);
            for (int i = 0; i < cfg.Args.Count; i++)
            {
                if (cfg.Args[i] == null)
                {
                    throw new InvalidDataException(path + ": portal_args holds a null");
                }
                cfg.Args[i] = Expand(cfg.Args[i]);
            }
            if (!File.Exists(cfg.Exe))
            {
                throw new FileNotFoundException("the MiOS Portal is not at " + cfg.Exe);
            }
            return cfg;
        }

        private static string Expand(string value)
        {
            return Environment.ExpandEnvironmentVariables(value);
        }

        // CommandLineToArgvW's rules: backslashes double only before a quote or the closing quote.
        private static string Quote(string arg)
        {
            if (arg.Length > 0 && arg.IndexOfAny(new char[] { ' ', '\t', '\n', '\v', '"' }) < 0)
            {
                return arg;
            }
            StringBuilder sb = new StringBuilder("\"");
            for (int i = 0; ; i++)
            {
                int slashes = 0;
                while (i < arg.Length && arg[i] == '\\')
                {
                    slashes++;
                    i++;
                }
                if (i == arg.Length)
                {
                    sb.Append('\\', slashes * 2);
                    break;
                }
                if (arg[i] == '"')
                {
                    sb.Append('\\', slashes * 2 + 1).Append('"');
                }
                else
                {
                    sb.Append('\\', slashes).Append(arg[i]);
                }
            }
            return sb.Append('"').ToString();
        }

        private static void Start(Config cfg)
        {
            StringBuilder line = new StringBuilder(Quote(cfg.Exe));
            foreach (string a in cfg.Args)
            {
                line.Append(' ').Append(Quote(a));
            }
            IntPtr size = IntPtr.Zero;
            InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref size);
            IntPtr attrs = Marshal.AllocHGlobal(size);
            IntPtr policy = Marshal.AllocHGlobal(sizeof(uint));
            bool initialized = false;
            try
            {
                if (!InitializeProcThreadAttributeList(attrs, 1, 0, ref size))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "InitializeProcThreadAttributeList");
                }
                initialized = true;
                Marshal.WriteInt32(policy, (int)PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_ENABLE_PROCESS_TREE);
                if (!UpdateProcThreadAttribute(attrs, 0, PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY, policy,
                                               new IntPtr(sizeof(uint)), IntPtr.Zero, IntPtr.Zero))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "UpdateProcThreadAttribute(DESKTOP_APP_POLICY)");
                }
                STARTUPINFOEX si = new STARTUPINFOEX();
                si.StartupInfo.cb = Marshal.SizeOf(typeof(STARTUPINFOEX));
                si.lpAttributeList = attrs;
                PROCESS_INFORMATION pi;
                if (!CreateProcess(cfg.Exe, line, IntPtr.Zero, IntPtr.Zero, false,
                                   EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT, IntPtr.Zero,
                                   Path.GetDirectoryName(cfg.Exe), ref si, out pi))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateProcess " + cfg.Exe);
                }
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                Log("started " + cfg.Exe + " (pid " + pi.dwProcessId + ")");
            }
            finally
            {
                if (initialized)
                {
                    DeleteProcThreadAttributeList(attrs);
                }
                Marshal.FreeHGlobal(policy);
                Marshal.FreeHGlobal(attrs);
            }
        }

        // Apps the home starts beside the Portal (the MiOS command palette): Xbox mode holds HKCU Run startup apps back
        // for minutes after sign-in. A running companion only receives the arguments; a missing one is logged.
        private static void StartCompanions(Config cfg)
        {
            if (cfg.Companions == null)
            {
                return;
            }
            foreach (Companion c in cfg.Companions)
            {
                if (c == null || string.IsNullOrEmpty(c.Aumid))
                {
                    continue;
                }
                try
                {
                    IApplicationActivationManager manager = (IApplicationActivationManager)new ApplicationActivationManager();
                    uint pid;
                    int hr = manager.ActivateApplication(c.Aumid, c.Args ?? "", 0, out pid);
                    Log(hr == 0 ? "companion " + c.Aumid + " (pid " + pid + ")" : "companion " + c.Aumid + ": 0x" + hr.ToString("X8"));
                }
                catch (Exception e)
                {
                    Log("companion " + c.Aumid + ": " + e.Message);
                }
            }
        }

        // The MiOS Portal's processes: every process of this session whose image is portal_exe.
        private static List<Process> Portal(string exe)
        {
            string full = Path.GetFullPath(exe);
            List<Process> found = new List<Process>();
            foreach (Process p in Process.GetProcessesByName(Path.GetFileNameWithoutExtension(full)))
            {
                try
                {
                    if (string.Equals(Path.GetFullPath(p.MainModule.FileName), full, StringComparison.OrdinalIgnoreCase))
                    {
                        found.Add(p);
                        continue;
                    }
                }
                catch (Win32Exception)
                {
                    // another user's or an elevated process: never the Portal of this session
                }
                catch (InvalidOperationException)
                {
                    // exited while being read
                }
                p.Dispose();
            }
            return found;
        }

        private static void Focus(List<Process> running)
        {
            foreach (Process p in running)
            {
                p.Refresh();
                IntPtr window = p.MainWindowHandle;
                if (window == IntPtr.Zero)
                {
                    continue;
                }
                if (IsIconic(window))
                {
                    ShowWindow(window, SW_RESTORE);
                }
                SetForegroundWindow(window);
                return;
            }
        }

        private static void WaitForPortal(string exe)
        {
            int waited = 0;
            List<Process> running = Portal(exe);
            while (running.Count == 0 && waited < StartGraceMs)
            {
                Thread.Sleep(PollMs);
                waited += PollMs;
                running = Portal(exe);
            }
            while (running.Count > 0)
            {
                foreach (Process p in running)
                {
                    p.WaitForExit();
                    p.Dispose();
                }
                running = Portal(exe);
            }
            Log("the MiOS Portal exited");
        }

        private static void Log(string message)
        {
            try
            {
                string dir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "MiOS");
                Directory.CreateDirectory(dir);
                File.AppendAllText(Path.Combine(dir, "portal-home.log"),
                                   DateTime.UtcNow.ToString("o") + " " + message + Environment.NewLine, Encoding.UTF8);
            }
            catch (IOException)
            {
            }
            catch (UnauthorizedAccessException)
            {
            }
        }
    }
}
