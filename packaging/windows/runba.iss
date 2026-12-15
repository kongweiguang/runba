; @author kongweiguang
; Runba Windows 安装包（Inno Setup 6.7）：
; - 仅打包三个 Release 可执行文件、README 与图标；不预装插件/测试数据/测试密钥。
; - 真实模式安装写到当前用户目录，测试模式只写隔离临时目录；安装模式证明作为受跟踪文件随安装事务写入。
; - 卸载清数据前必须验证安装模式证明、参数一致性和路径无重解析点；缺失/损坏/冲突/重解析一律拒绝清除。
; - 所有路径/锁/VCRUNTIME 预检都在安装前完成；打包阶段由测试模式独占故障注入验证中途失败回滚。

#ifndef Version
  #define Version "1.0.0"
#endif
#ifndef VersionNumeric
  #define VersionNumeric "1.0.0.0"
#endif
#ifndef Arch
  #define Arch "x64"
#endif
#ifndef SourceDir
  #error SourceDir must be passed by package.ps1
#endif
#ifndef OutputDir
  #error OutputDir must be passed by package.ps1
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "Runba-" + Version + "-windows-" + Arch + "-setup"
#endif

#if Arch == "x64"
  #define ArchAllowed "x64compatible"
  #define ArchInstallMode "x64compatible"
#elif Arch == "arm64"
  #define ArchAllowed "arm64"
  #define ArchInstallMode "arm64"
#else
  #error Unsupported Arch define
#endif

[Setup]
AppId={{6F0E94C7-3D2A-4B9B-9F31-5F4D9B0A7C24}
AppName=Runba
AppVersion={#Version}
AppVerName=Runba {#Version}
AppPublisher=Runba
VersionInfoVersion={#VersionNumeric}
VersionInfoCompany=Runba
VersionInfoDescription=Runba {#Version} Setup (English / 简体中文)
VersionInfoProductName=Runba
DefaultDirName={localappdata}\Programs\Runba
DefaultGroupName=Runba
DisableProgramGroupPage=yes
DisableStartupPrompt=yes
AllowNoIcons=yes
PrivilegesRequired=lowest
ChangesAssociations=no
ChangesEnvironment=no
CreateUninstallRegKey=no
Uninstallable=yes
UninstallDisplayIcon={app}\Runba.ico
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
SetupIconFile=runba.ico
WizardStyle=modern dynamic
WizardImageFile=wizard-large.bmp
WizardSmallImageFile=wizard-small.bmp
Compression=lzma2/normal
SolidCompression=yes
ArchitecturesAllowed={#ArchAllowed}
ArchitecturesInstallIn64BitMode={#ArchInstallMode}
CloseApplications=no
RestartApplications=no
ShowLanguageDialog=auto

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinesesimplified"; MessagesFile: "ChineseSimplified.isl"

[Messages]
english.WelcomeLabel1=Welcome to the Runba Setup Wizard
chinesesimplified.WelcomeLabel1=欢迎使用 Runba 安装向导
english.WelcomeLabel2=This installs Runba {#Version} ({#Arch}) for the current user.%n%nMain program only: no plugins, test data, or test keys are included. Plugins require a configured signed market or a local package accepted by source and permission checks.%n%nClick Next to continue.
chinesesimplified.WelcomeLabel2=将为当前用户安装 Runba {#Version}（{#Arch}）。%n%n仅安装主程序，不预装插件，也不附带测试数据或测试密钥；插件需使用已配置的签名市场或通过来源与权限检查的本地包。%n%n点击“下一步”继续。
english.SelectDirLabel3=Runba will be installed in the following folder. Administrator rights are not required.
chinesesimplified.SelectDirLabel3=Runba 将安装到以下文件夹，无需管理员权限。
english.ReadyLabel1=Setup is ready to install Runba {#Version}.
chinesesimplified.ReadyLabel1=安装程序已准备好安装 Runba {#Version}。
english.FinishedHeadingLabel=Runba {#Version} is installed
chinesesimplified.FinishedHeadingLabel=Runba {#Version} 安装完成
english.FinishedLabelNoIcons=Runba {#Version} has been installed for the current user.%n%nOnly the main program is installed. A configured signed market or accepted local package is needed before installing plugins.
chinesesimplified.FinishedLabelNoIcons=已为当前用户安装 Runba {#Version}。%n%n本次仅安装主程序；安装插件前需配置签名市场或导入通过检查的本地包。
english.FinishedLabel=Runba {#Version} has been installed for the current user.%n%nOnly the main program is installed. A configured signed market or accepted local package is needed before installing plugins.
chinesesimplified.FinishedLabel=已为当前用户安装 Runba {#Version}。%n%n本次仅安装主程序；安装插件前需配置签名市场或导入通过检查的本地包。
english.ConfirmUninstall=Remove Runba {#Version}?%n%nYour settings, history, and plugin data are kept by default.
chinesesimplified.ConfirmUninstall=要卸载 Runba {#Version} 吗？%n%n默认保留设置、历史与插件数据。

[CustomMessages]
english.AdditionalIcons=Additional shortcuts:
chinesesimplified.AdditionalIcons=附加快捷方式：
english.CreateDesktopIcon=Create a &desktop shortcut
chinesesimplified.CreateDesktopIcon=创建桌面快捷方式(&D)
english.LaunchProgram=Launch Runba
chinesesimplified.LaunchProgram=启动 Runba
english.DataPrompt=Delete Runba user data (settings, history, and plugin data) as well?%n%nChoose No to keep your data (recommended).
chinesesimplified.DataPrompt=是否同时删除 Runba 用户数据（设置、历史与插件数据）？%n%n选择“否”将保留数据（推荐）。
english.MissingVcruntime=Microsoft Visual C++ runtime (VCRUNTIME140.dll) was not found.%n%nInstall the Microsoft Visual C++ 2015-2022 Redistributable matching this Windows architecture from Microsoft's official page, then run Setup again:%nhttps://learn.microsoft.com/cpp/windows/latest-supported-vc-redist
chinesesimplified.MissingVcruntime=未检测到 Microsoft Visual C++ 运行库（VCRUNTIME140.dll）。%n%n请从微软官方页面下载并安装与当前 Windows 架构匹配的 Microsoft Visual C++ 2015–2022 Redistributable，然后重新运行安装程序：%nhttps://learn.microsoft.com/cpp/windows/latest-supported-vc-redist
english.TestDirNotInTemp=Refused: test mode requires an installation directory inside the isolated TEMP folder.
chinesesimplified.TestDirNotInTemp=已拒绝：测试模式要求安装目录位于隔离的 TEMP 目录内。
english.UnsafeDir=Refused: the installation directory is unsafe.
chinesesimplified.UnsafeDir=已拒绝：安装目录不安全。
english.InvalidTestData=Refused: test mode requires a safe relative TESTDATA path.
chinesesimplified.InvalidTestData=已拒绝：测试模式要求提供安全的相对 TESTDATA 路径。
english.ProofWriteFailed=Refused: could not create or verify the installation mode proof before installing.
chinesesimplified.ProofWriteFailed=已拒绝：安装前无法创建或校验安装模式证明。
english.IsolationRootFailed=Refused: could not create the dedicated isolated test root and identifier.
chinesesimplified.IsolationRootFailed=已拒绝：无法创建专属测试隔离根与标识。
english.InvalidInstallProof=Uninstall stopped: the installation mode proof is missing, corrupt, or conflicting.
chinesesimplified.InvalidInstallProof=卸载已停止：安装模式证明缺失、损坏或冲突。
english.UpgradeBackupFailed=Refused: could not back up the existing installation before upgrading.
chinesesimplified.UpgradeBackupFailed=已拒绝：升级前无法备份现有安装。
english.TargetConflict=Refused: a target path is occupied by a directory or is not writable: %1
chinesesimplified.TargetConflict=已拒绝：目标路径被目录占用或不可写：%1
english.TargetLocked=Refused: a file is in use. Close Runba and try again: %1
chinesesimplified.TargetLocked=已拒绝：文件正在使用中，请关闭 Runba 后重试：%1
english.UninstallLocked=Uninstall stopped: an installed file is in use. Close Runba and try again:%n%n%1
chinesesimplified.UninstallLocked=卸载已停止：安装文件正在使用中，请关闭 Runba 后重试：%n%n%1

[Files]
Source: "{#SourceDir}\runba.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\runba-script-worker.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\runba-plugin-host.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "files\README.txt"; DestDir: "{app}"; DestName: "README.txt"; Flags: ignoreversion
Source: "runba.ico"; DestDir: "{app}"; DestName: "Runba.ico"; Flags: ignoreversion
Source: "files\install-mode-installed.txt"; DestDir: "{app}"; DestName: ".runba-install-mode"; Flags: ignoreversion; Check: IsRealMode
Source: "{tmp}\runba-mode-proof.txt"; DestDir: "{app}"; DestName: ".runba-install-mode"; Flags: external ignoreversion; Check: IsTestMode
Source: "{tmp}\runba-p24-fault-missing.bin"; DestDir: "{app}"; DestName: ".runba-p24-fault"; Flags: external ignoreversion; Check: TriggerTestFault

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Icons]
Name: "{group}\Runba"; Filename: "{app}\runba.exe"; WorkingDir: "{app}"; IconFilename: "{app}\Runba.ico"; Check: IsRealMode
Name: "{autodesktop}\Runba"; Filename: "{app}\runba.exe"; WorkingDir: "{app}"; IconFilename: "{app}\Runba.ico"; Tasks: desktopicon; Check: IsRealMode

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1"; ValueType: string; ValueName: "DisplayName"; ValueData: "Runba {#Version}"; Flags: uninsdeletekey; Check: IsRealMode
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1"; ValueType: string; ValueName: "DisplayVersion"; ValueData: "{#Version}"; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1"; ValueType: string; ValueName: "Publisher"; ValueData: "Runba"; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1"; ValueType: string; ValueName: "InstallLocation"; ValueData: "{app}"; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1"; ValueType: string; ValueName: "DisplayIcon"; ValueData: "{app}\Runba.ico"; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1"; ValueType: string; ValueName: "UninstallString"; ValueData: """{app}\unins000.exe"""; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1"; ValueType: string; ValueName: "QuietUninstallString"; ValueData: """{app}\unins000.exe"" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART"; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1"; ValueType: dword; ValueName: "NoModify"; ValueData: "1"; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Uninstall\Runba_is1"; ValueType: dword; ValueName: "NoRepair"; ValueData: "1"; Flags: uninsdeletevalue; Check: IsRealMode
; .runba 当前用户“打开方式”登记：只写 OpenWithProgids/自建 ProgID/Applications/Capabilities，
; 不写 .runba 默认值、不创建 UserChoice，不覆盖用户已有选择；便携与测试模式通过 Check: IsRealMode 完全跳过。
; Inno 安装按条目顺序记录、卸载从日志末尾逆序撤销；条目须按外层键→内层键→值排列，
; 卸载时才能先删 Runba.runba 值，再逐层删除空键而不残留空 OpenWithProgids 键。
Root: HKCU; Subkey: "Software\Classes\.runba"; Flags: uninsdeletekeyifempty; Check: IsRealMode
Root: HKCU; Subkey: "Software\Classes\.runba\OpenWithProgids"; Flags: uninsdeletekeyifempty; Check: IsRealMode
Root: HKCU; Subkey: "Software\Classes\.runba\OpenWithProgids"; ValueType: string; ValueName: "Runba.runba"; ValueData: ""; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\Classes\Runba.runba"; ValueType: string; ValueName: ""; ValueData: "Runba 插件包"; Flags: uninsdeletekey; Check: IsRealMode
Root: HKCU; Subkey: "Software\Classes\Runba.runba"; ValueType: string; ValueName: "FriendlyTypeName"; ValueData: "Runba 插件包"; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\Classes\Runba.runba\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\Runba.ico"; Flags: uninsdeletekey; Check: IsRealMode
Root: HKCU; Subkey: "Software\Classes\Runba.runba\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\runba.exe"" ""%1"""; Flags: uninsdeletekey; Check: IsRealMode
Root: HKCU; Subkey: "Software\Classes\Applications\Runba.exe"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "Runba"; Flags: uninsdeletekey; Check: IsRealMode
Root: HKCU; Subkey: "Software\Classes\Applications\Runba.exe\SupportedTypes"; ValueType: string; ValueName: ".runba"; ValueData: ""; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\Classes\Applications\Runba.exe\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\runba.exe"" ""%1"""; Flags: uninsdeletekey; Check: IsRealMode
Root: HKCU; Subkey: "Software\Runba\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "Runba"; Flags: uninsdeletekey; Check: IsRealMode
Root: HKCU; Subkey: "Software\Runba\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Runba desktop launcher and plugin host"; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\Runba\Capabilities\FileAssociations"; ValueType: string; ValueName: ".runba"; ValueData: "Runba.runba"; Flags: uninsdeletevalue; Check: IsRealMode
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "Runba"; ValueData: "Software\Runba\Capabilities"; Flags: uninsdeletevalue; Check: IsRealMode

[Run]
Filename: "{app}\runba.exe"; WorkingDir: "{app}"; Description: "{cm:LaunchProgram,Runba}"; Flags: nowait postinstall skipifsilent; Check: IsRealMode

[UninstallDelete]
Type: files; Name: "{app}\.runba-install-mode"
Type: files; Name: "{app}\.runba-testmode"

[Code]
const
  ATTR_REPARSE = $0400;
  ATTR_DIRECTORY = $0010;
  ATTR_INVALID = $FFFFFFFF;

var
  TestMode: Boolean;
  TestDataRel: String;
  TestFault: String;
  UpgradeBackupDir: String;
  UpgradeAppDir: String;
  UpgradeBackupActive: Boolean;
  InstallFinishedOk: Boolean;
  TestTempRootUsed: String;
  TestRootPath: String;
  TestRootId: String;
  TestRootCreatedHere: Boolean;
  ParsedTestTemp: String;
  ParsedTestRoot: String;
  ParsedTestId: String;
  UninstallTestMode: Boolean;
  UninstallTestDataRel: String;
  UninstallClearData: Boolean;
  UninstallDataClearAllowed: Boolean;
  UninstallTestRoot: String;
  UninstallTestTemp: String;
  UninstallTestId: String;

function GetFileAttributesW(lpFileName: String): LongWord; external 'GetFileAttributesW@kernel32.dll stdcall';
function GetCurrentProcessId(): LongWord; external 'GetCurrentProcessId@kernel32.dll stdcall';
function GetTickCount(): LongWord; external 'GetTickCount@kernel32.dll stdcall';

/// 将路径规范化并去掉末尾分隔符（盘符根除外），用于前缀比较与防越界判定。
function NormalizePath(const Value: String): String;
var
  P: String;
begin
  P := Trim(Value);
  if P = '' then
  begin
    Result := '';
    Exit;
  end;
  P := ExpandFileName(P);
  while (Length(P) > 3) and (P[Length(P)] = '\') do
    Delete(P, Length(P), 1);
  Result := P;
end;

/// 判断是否为带盘符的绝对 Windows 路径；UNC 与相对路径一律不用于隔离安装。
function IsAbsoluteDrivePath(const P: String): Boolean;
begin
  Result := (Length(P) >= 3) and
    (((P[1] >= 'A') and (P[1] <= 'Z')) or ((P[1] >= 'a') and (P[1] <= 'z'))) and
    (P[2] = ':') and (P[3] = '\');
end;

/// 拒绝含 . 或 .. 组件的路径，防止用户输入或测试参数借路径段逃逸隔离根。
function HasParentComponent(const P: String): Boolean;
var
  Rest, Part: String;
  Index: Integer;
begin
  Result := False;
  Rest := P;
  while Rest <> '' do
  begin
    Index := Pos('\', Rest);
    if Index = 0 then
    begin
      Part := Rest;
      Rest := '';
    end
    else
    begin
      Part := Copy(Rest, 1, Index - 1);
      Delete(Rest, 1, Index);
    end;
    if (Part = '.') or (Part = '..') then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

/// 大小写不敏感地判断 Child 是否位于 Parent 目录之内，且不等于 Parent 本身。
function IsUnderPath(const Child, Parent: String): Boolean;
var
  Prefix: String;
begin
  if (Child = '') or (Parent = '') then
  begin
    Result := False;
    Exit;
  end;
  Prefix := AddBackslash(Parent);
  Result := (Length(Child) > Length(Prefix)) and
    (CompareText(Copy(Child, 1, Length(Prefix)), Prefix) = 0);
end;

/// 校验测试数据相对子目录只含安全字符，禁止盘符、绝对路径与父目录引用。
function IsSafeRelativeSubdir(const Value: String): Boolean;
var
  Index: Integer;
  Ch: Char;
begin
  Result := False;
  if (Value = '') or (Value = '.') or (Value = '..') then
    Exit;
  if (Value[1] = '\') or (Value[1] = '/') or (Pos(':', Value) > 0) then
    Exit;
  if Pos('..', Value) > 0 then
    Exit;
  for Index := 1 to Length(Value) do
  begin
    Ch := Value[Index];
    if not (((Ch >= 'a') and (Ch <= 'z')) or ((Ch >= 'A') and (Ch <= 'Z')) or
      ((Ch >= '0') and (Ch <= '9')) or (Ch = '_') or (Ch = '-') or (Ch = '.') or (Ch = '\')) then
      Exit;
  end;
  Result := True;
end;

/// 返回安装时测试运行根（TEMP）；仅安装阶段使用，卸载阶段禁止用它决定删除目标。
function GetTestRoot(): String;
var
  Raw: String;
begin
  Raw := GetEnv('TEMP');
  if Raw = '' then
    Raw := GetEnv('TMP');
  Result := NormalizePath(Raw);
end;

/// 判断 Child 是否等于 Parent 或位于 Parent 之内（大小写不敏感）。
function SameOrUnderPath(const Child, Parent: String): Boolean;
var
  C, P: String;
begin
  Result := False;
  if (Child = '') or (Parent = '') then
    Exit;
  C := NormalizePath(Child);
  P := NormalizePath(Parent);
  if CompareText(C, P) = 0 then
    Result := True
  else
    Result := IsUnderPath(C, P);
end;

/// 检查路径是否可能与真实用户 AppData/用户主目录/Runba 真实数据目录重叠；测试隔离根与清理目标必须返回 False。
function IsUnsafeIsolationPath(const P: String): Boolean;
var
  PathNorm, UA, LA, UP, UR, LR: String;
begin
  Result := True;
  if (P = '') or (not IsAbsoluteDrivePath(P)) then
    Exit;
  PathNorm := NormalizePath(P);
  UA := NormalizePath(ExpandConstant('{userappdata}'));
  LA := NormalizePath(ExpandConstant('{localappdata}'));
  UP := NormalizePath(GetEnv('USERPROFILE'));
  // 候选路径不得等于或成为真实用户主目录/AppData 的祖先，避免把真实用户目录或 AppData 作为清理范围。
  if ((UA <> '') and SameOrUnderPath(UA, PathNorm)) or
     ((LA <> '') and SameOrUnderPath(LA, PathNorm)) or
     ((UP <> '') and SameOrUnderPath(UP, PathNorm)) then
    Exit;
  // 与真实安装版 AppData\Runba、LocalAppData\Runba 任一方向重叠都拒绝。
  if UA <> '' then
  begin
    UR := AddBackslash(UA) + 'Runba';
    if SameOrUnderPath(PathNorm, UR) or SameOrUnderPath(UR, PathNorm) then
      Exit;
  end;
  if LA <> '' then
  begin
    LR := AddBackslash(LA) + 'Runba';
    if SameOrUnderPath(PathNorm, LR) or SameOrUnderPath(LR, PathNorm) then
      Exit;
  end;
  Result := False;
end;

/// 隔离根标识只允许 ASCII 安全字符，避免路径拼接或日志注入。
function IsSafeIsolationId(const Id: String): Boolean;
var
  Index: Integer;
  Ch: Char;
begin
  Result := False;
  if (Id = '') or (Length(Id) > 64) then
    Exit;
  for Index := 1 to Length(Id) do
  begin
    Ch := Id[Index];
    if not (((Ch >= 'a') and (Ch <= 'z')) or ((Ch >= 'A') and (Ch <= 'Z')) or
      ((Ch >= '0') and (Ch <= '9')) or (Ch = '_') or (Ch = '-')) then
      Exit;
  end;
  Result := True;
end;

/// 返回文件是否为普通、非重解析、大小不超过上限的规则文件，避免标记/证明被链接或巨大文件绕过。
function IsRegularSmallFile(const Path: String; MaxBytes: LongWord): Boolean;
var
  Attrs: LongWord;
  FindRec: TFindRec;
  Bad: Boolean;
begin
  Result := False;
  Attrs := GetFileAttributesW(Path);
  if (Attrs = ATTR_INVALID) or ((Attrs and ATTR_DIRECTORY) <> 0) or ((Attrs and ATTR_REPARSE) <> 0) then
    Exit;
  if not FindFirst(Path, FindRec) then
    Exit;
  Bad := False;
  try
    if (((FindRec.Attributes and ATTR_REPARSE) <> 0) or ((FindRec.Attributes and ATTR_DIRECTORY) <> 0)) or
       (FindRec.SizeHigh <> 0) or (FindRec.SizeLow > MaxBytes) then
      Bad := True;
  finally
    FindClose(FindRec);
  end;
  Result := not Bad;
end;

/// 沿路径逐级查询属性，发现任意已存在组件为符号链接/目录联接等重解析点时拒绝，阻断路径重解析逃逸。
function HasReparseComponent(const Path: String): Boolean;
var
  Cursor, Rest, Segment: String;
  Index: Integer;
  Attrs: LongWord;
begin
  Result := False;
  if (Path = '') or (Length(Path) < 3) or (not IsAbsoluteDrivePath(Path)) then
    Exit;
  Cursor := Copy(Path, 1, 3);
  Attrs := GetFileAttributesW(Cursor);
  if (Attrs <> ATTR_INVALID) and ((Attrs and ATTR_REPARSE) <> 0) then
  begin
    Result := True;
    Exit;
  end;
  Rest := Copy(Path, 4, Length(Path));
  while Rest <> '' do
  begin
    Index := Pos('\', Rest);
    if Index = 0 then
    begin
      Segment := Rest;
      Rest := '';
    end
    else
    begin
      Segment := Copy(Rest, 1, Index - 1);
      Delete(Rest, 1, Index);
    end;
    if Segment <> '' then
    begin
      Cursor := AddBackslash(Cursor) + Segment;
      Attrs := GetFileAttributesW(Cursor);
      if Attrs = ATTR_INVALID then
        Break;
      if (Attrs and ATTR_REPARSE) <> 0 then
      begin
        Result := True;
        Exit;
      end;
    end;
  end;
end;

/// 验证安装时创建的专属隔离根：必须位于绑定 TEMP 下、目录名含固定前缀与标识、普通目录非重解析、标识文件内容匹配。
function ValidateBoundIsolationRoot(const Root, Id: String): Boolean;
var
  RootNorm, MarkerPath: String;
  Attrs: LongWord;
  Lines: TArrayOfString;
begin
  Result := False;
  if (Id = '') or (not IsSafeIsolationId(Id)) then
    Exit;
  RootNorm := NormalizePath(Root);
  if (RootNorm = '') or (not IsAbsoluteDrivePath(RootNorm)) or (Length(RootNorm) <= 3) or
     HasParentComponent(RootNorm) then
    Exit;
  if CompareText(ExtractFileName(RootNorm), 'runba-isolated-' + Id) <> 0 then
    Exit;
  if IsUnsafeIsolationPath(RootNorm) or HasReparseComponent(RootNorm) then
    Exit;
  Attrs := GetFileAttributesW(RootNorm);
  if (Attrs = ATTR_INVALID) or ((Attrs and ATTR_DIRECTORY) = 0) or ((Attrs and ATTR_REPARSE) <> 0) then
    Exit;
  MarkerPath := AddBackslash(RootNorm) + '.runba-isolation-id';
  if not IsRegularSmallFile(MarkerPath, 512) then
    Exit;
  if not LoadStringsFromFile(MarkerPath, Lines) then
    Exit;
  if Length(Lines) <> 2 then
    Exit;
  if Lines[0] <> 'RUNBA_ISOLATION_ID=2' then
    Exit;
  if Lines[1] <> 'TOKEN=' + Id then
    Exit;
  Result := True;
end;

/// 在安装时 TEMP 下创建唯一专属隔离根与标识文件；失败时不留下半成品根并返回 False。
function CreateDedicatedTestRoot(const TestTempRoot: String; var Root, Id: String): Boolean;
var
  Base, IdBase, Candidate: String;
  Attempt: Integer;
  Attrs: LongWord;
  Lines: TArrayOfString;
begin
  Result := False;
  Root := '';
  Id := '';
  Base := NormalizePath(TestTempRoot);
  if (Base = '') or (not IsAbsoluteDrivePath(Base)) or HasParentComponent(Base) then
    Exit;
  if IsUnsafeIsolationPath(Base) or HasReparseComponent(Base) or (not DirExists(Base)) then
    Exit;
  IdBase := 'p' + IntToStr(GetCurrentProcessId()) + '-' + IntToStr(GetTickCount());
  for Attempt := 0 to 99 do
  begin
    if Attempt = 0 then
      Id := IdBase
    else
      Id := IdBase + '-' + IntToStr(Attempt);
    Candidate := AddBackslash(Base) + 'runba-isolated-' + Id;
    if GetFileAttributesW(Candidate) <> ATTR_INVALID then
      Continue;
    if not CreateDir(Candidate) then
      Continue;
    Attrs := GetFileAttributesW(Candidate);
    if (Attrs = ATTR_INVALID) or ((Attrs and ATTR_DIRECTORY) = 0) or ((Attrs and ATTR_REPARSE) <> 0) then
    begin
      DelTree(Candidate, True, True, True);
      Exit;
    end;
    SetArrayLength(Lines, 2);
    Lines[0] := 'RUNBA_ISOLATION_ID=2';
    Lines[1] := 'TOKEN=' + Id;
    if not SaveStringsToUTF8FileWithoutBOM(AddBackslash(Candidate) + '.runba-isolation-id', Lines, False) then
    begin
      DelTree(Candidate, True, True, True);
      Exit;
    end;
    if not ValidateBoundIsolationRoot(Candidate, Id) then
    begin
      DelTree(Candidate, True, True, True);
      Exit;
    end;
    Root := NormalizePath(Candidate);
    Result := True;
    Exit;
  end;
end;

/// 递归扫描待删除目录树，任意子项为重解析点即拒绝整次清理，避免目录联接把删除引向根外。
function TreeHasReparse(const Dir: String; Depth: Integer): Boolean;
var
  FindRec: TFindRec;
  Child: String;
begin
  Result := False;
  if Depth > 48 then
  begin
    Result := True;
    Exit;
  end;
  if not FindFirst(AddBackslash(Dir) + '*', FindRec) then
    Exit;
  try
    repeat
      if (FindRec.Name <> '.') and (FindRec.Name <> '..') then
      begin
        if (FindRec.Attributes and ATTR_REPARSE) <> 0 then
        begin
          Result := True;
          Exit;
        end;
        if (FindRec.Attributes and ATTR_DIRECTORY) <> 0 then
        begin
          Child := AddBackslash(Dir) + FindRec.Name;
          if TreeHasReparse(Child, Depth + 1) then
          begin
            Result := True;
            Exit;
          end;
        end;
      end;
    until not FindNext(FindRec);
  finally
    FindClose(FindRec);
  end;
end;

/// 验证待清数据目录本身、祖先链与整棵子树都不含重解析点，且只接受名为 Runba 的目录。
function ValidateSafeRunbaDir(const Dir: String): Boolean;
var
  Attrs: LongWord;
  LowerSuffix: String;
begin
  Result := False;
  if (Dir = '') or (Length(Dir) <= 8) or (not IsAbsoluteDrivePath(Dir)) or HasParentComponent(Dir) then
    Exit;
  LowerSuffix := LowerCase(Copy(Dir, Length(Dir) - 5, 6));
  if LowerSuffix <> '\runba' then
    Exit;
  if HasReparseComponent(Dir) then
    Exit;
  Attrs := GetFileAttributesW(Dir);
  if Attrs = ATTR_INVALID then
  begin
    Result := True;
    Exit;
  end;
  if ((Attrs and ATTR_DIRECTORY) = 0) or ((Attrs and ATTR_REPARSE) <> 0) then
    Exit;
  if TreeHasReparse(Dir, 0) then
    Exit;
  Result := True;
end;

/// 先校验两个数据目录都安全再删除，任一目录存在重解析点或异常时整次拒绝清除。
procedure DeleteSafeRunbaDirs(const Dir1, Dir2: String);
begin
  if (not ValidateSafeRunbaDir(Dir1)) or (not ValidateSafeRunbaDir(Dir2)) then
  begin
    Log('Data cleanup refused: reparse point or unsafe target path');
    Exit;
  end;
  if DirExists(Dir1) then
  begin
    DelTree(Dir1, True, True, True);
    Log('Removed user data directory: ' + Dir1);
  end;
  if DirExists(Dir2) then
  begin
    DelTree(Dir2, True, True, True);
    Log('Removed user data directory: ' + Dir2);
  end;
end;

/// 统一安装目录安全检查：真实模式拒绝系统目录，测试模式还要求位于隔离 TEMP 内且无重解析组件。
function ValidateInstallDir(const Dir: String; IsTest: Boolean): String;
var
  P, L, TempRoot, UserProfile: String;
begin
  Result := '';
  P := NormalizePath(Dir);
  if (P = '') or (not IsAbsoluteDrivePath(P)) or (Length(P) <= 3) or HasParentComponent(P) then
  begin
    Result := CustomMessage('UnsafeDir');
    Exit;
  end;
  L := LowerCase(P);
  if (L = 'c:\windows') or (Pos('c:\windows\', L) = 1) or
     (L = 'c:\program files') or (Pos('c:\program files\', L) = 1) or
     (L = 'c:\program files (x86)') or (Pos('c:\program files (x86)\', L) = 1) or
     (L = 'c:\programdata') or (Pos('c:\programdata\', L) = 1) then
  begin
    Result := CustomMessage('UnsafeDir');
    Exit;
  end;
  UserProfile := NormalizePath(GetEnv('USERPROFILE'));
  if (UserProfile <> '') and (CompareText(P, UserProfile) = 0) then
  begin
    Result := CustomMessage('UnsafeDir');
    Exit;
  end;
  if IsTest then
  begin
    TempRoot := GetTestRoot();
    if (TempRoot = '') or (not IsAbsoluteDrivePath(TempRoot)) or
       IsUnsafeIsolationPath(TempRoot) or IsUnsafeIsolationPath(P) or
       (not IsUnderPath(P, TempRoot)) or HasReparseComponent(P) then
    begin
      Result := CustomMessage('TestDirNotInTemp');
      Exit;
    end;
  end;
end;

/// 检查现有目标文件是否被占用/只读；用独占只读打开避免修改属性，失败即中止安装。
function CheckTargetWritable(const Path: String): String;
var
  Stream: TFileStream;
begin
  Result := '';
  if DirExists(Path) then
  begin
    Result := FmtMessage(CustomMessage('TargetConflict'), [Path]);
    Exit;
  end;
  if FileExists(Path) then
  begin
    try
      Stream := TFileStream.Create(Path, fmOpenRead or fmShareExclusive);
      Stream.Free;
    except
      Result := FmtMessage(CustomMessage('TargetLocked'), [Path]);
      Exit;
    end;
  end;
end;

/// 检查安装目录的祖先路径中没有普通文件阻挡；防止把目录建到文件之下造成半安装。
function CheckAncestorsNotFiles(const Dir: String): String;
var
  Cursor: String;
begin
  Result := '';
  Cursor := ExtractFileDir(Dir);
  while (Cursor <> '') and (Length(Cursor) > 3) do
  begin
    if FileExists(Cursor) then
    begin
      Result := FmtMessage(CustomMessage('TargetConflict'), [Cursor]);
      Exit;
    end;
    if DirExists(Cursor) then
      Break;
    Cursor := ExtractFileDir(Cursor);
  end;
end;

/// 生成测试安装模式证明（UTF-8 多行）并绑定安装时 TEMP、专属隔离根与标识；卸载后不得依赖动态 TEMP。
function WriteTestProofFile(const Path: String): Boolean;
var
  Lines: TArrayOfString;
begin
  Result := False;
  if (TestTempRootUsed = '') or (TestRootPath = '') or (TestRootId = '') or (TestDataRel = '') then
    Exit;
  SetArrayLength(Lines, 6);
  Lines[0] := 'RUNBA_MODE_PROOF=2';
  Lines[1] := 'MODE=TEST';
  Lines[2] := 'TESTTEMP=' + TestTempRootUsed;
  Lines[3] := 'TESTROOT=' + TestRootPath;
  Lines[4] := 'TESTID=' + TestRootId;
  Lines[5] := 'TESTDATA=' + TestDataRel;
  Result := SaveStringsToUTF8FileWithoutBOM(Path, Lines, False);
end;

/// 回读测试证明暂存文件，逐行核对绑定内容，防止写后损坏被带入安装目录。
function TestProofFileMatches(const Path: String): Boolean;
var
  Lines: TArrayOfString;
begin
  Result := False;
  if not LoadStringsFromFile(Path, Lines) then
    Exit;
  if Length(Lines) <> 6 then
    Exit;
  Result := (Lines[0] = 'RUNBA_MODE_PROOF=2') and
            (Lines[1] = 'MODE=TEST') and
            (Lines[2] = 'TESTTEMP=' + TestTempRootUsed) and
            (Lines[3] = 'TESTROOT=' + TestRootPath) and
            (Lines[4] = 'TESTID=' + TestRootId) and
            (Lines[5] = 'TESTDATA=' + TestDataRel);
end;

/// 读取并严格校验安装模式证明，返回 INSTALLED/TEST/MISSING/INVALID/CONFLICT；任何异常/旧版/字段冲突均失败关闭。
function ReadModeProof(const AppDir: String; var DataRel: String): String;
var
  MarkerPath, LegacyPath, TestTempRaw, TestRootRaw, IdRaw, Rel: String;
  Attrs: LongWord;
  Lines: TArrayOfString;
  TestTemp, TestRoot: String;
begin
  Result := 'INVALID';
  DataRel := '';
  ParsedTestTemp := '';
  ParsedTestRoot := '';
  ParsedTestId := '';
  MarkerPath := AddBackslash(AppDir) + '.runba-install-mode';
  LegacyPath := AddBackslash(AppDir) + '.runba-testmode';
  Attrs := GetFileAttributesW(LegacyPath);
  if Attrs <> ATTR_INVALID then
  begin
    Result := 'CONFLICT';
    Exit;
  end;
  Attrs := GetFileAttributesW(MarkerPath);
  if Attrs = ATTR_INVALID then
  begin
    Result := 'MISSING';
    Exit;
  end;
  if not IsRegularSmallFile(MarkerPath, 4096) then
    Exit;
  if not LoadStringsFromFile(MarkerPath, Lines) then
    Exit;
  // 真实安装证明保持 v1 两行格式。
  if Length(Lines) = 2 then
  begin
    if (Lines[0] = 'RUNBA_MODE_PROOF=1') and (Lines[1] = 'MODE=INSTALLED') then
      Result := 'INSTALLED';
    Exit;
  end;
  // 测试证明必须 v2 六行，绑定安装时 TEMP、专属隔离根、标识与数据相对目录；旧版 v1 测试标记不再接受。
  if Length(Lines) <> 6 then
    Exit;
  if (Lines[0] <> 'RUNBA_MODE_PROOF=2') or (Lines[1] <> 'MODE=TEST') then
    Exit;
  if Copy(Lines[2], 1, 9) <> 'TESTTEMP=' then
    Exit;
  if Copy(Lines[3], 1, 9) <> 'TESTROOT=' then
    Exit;
  if Copy(Lines[4], 1, 7) <> 'TESTID=' then
    Exit;
  if Copy(Lines[5], 1, 9) <> 'TESTDATA=' then
    Exit;
  TestTempRaw := Copy(Lines[2], 10, Length(Lines[2]));
  TestRootRaw := Copy(Lines[3], 10, Length(Lines[3]));
  IdRaw := Copy(Lines[4], 8, Length(Lines[4]));
  Rel := Copy(Lines[5], 10, Length(Lines[5]));
  if (TestTempRaw = '') or (TestRootRaw = '') or (IdRaw = '') or (not IsSafeIsolationId(IdRaw)) or
     (not IsSafeRelativeSubdir(Rel)) then
    Exit;
  if (not IsAbsoluteDrivePath(TestTempRaw)) or (not IsAbsoluteDrivePath(TestRootRaw)) or
     HasParentComponent(TestTempRaw) or HasParentComponent(TestRootRaw) then
    Exit;
  TestTemp := NormalizePath(TestTempRaw);
  TestRoot := NormalizePath(TestRootRaw);
  if (TestTemp = '') or (TestRoot = '') then
    Exit;
  if IsUnsafeIsolationPath(TestTemp) or IsUnsafeIsolationPath(TestRoot) then
    Exit;
  if CompareText(ExtractFileDir(TestRoot), TestTemp) <> 0 then
    Exit;
  if not ValidateBoundIsolationRoot(TestRoot, IdRaw) then
    Exit;
  ParsedTestTemp := TestTemp;
  ParsedTestRoot := TestRoot;
  ParsedTestId := IdRaw;
  DataRel := Rel;
  Result := 'TEST';
end;

/// 检查 VCRUNTIME140.dll 是否可用；缺失时不下载任何软件，只返回提示微软官方下载页面。
function MissingVcruntime140(): Boolean;
begin
  Result := not (FileExists(ExpandConstant('{win}\System32\vcruntime140.dll')) or
    FileExists(ExpandConstant('{sys}\vcruntime140.dll')));
end;

/// 判断当前安装/卸载是否处于静默模式；Inno 的 WizardSilent 不可用于卸载器。
function IsSilentMode(): Boolean;
var
  Index: Integer;
  Arg: String;
begin
  Result := False;
  for Index := 1 to ParamCount do
  begin
    Arg := UpperCase(ParamStr(Index));
    if (Arg = '/SILENT') or (Arg = '/VERYSILENT') or
       (Arg = '-SILENT') or (Arg = '-VERYSILENT') then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

/// 真实模式判断：供 [Icons]/[Registry]/[Run]/证明文件在测试模式跳过全部系统级集成。
function IsRealMode(): Boolean;
begin
  Result := not TestMode;
end;

/// 测试模式判断：供 [Files] 选择测试证明文件，与真实模式证明互斥。
function IsTestMode(): Boolean;
begin
  Result := TestMode;
end;

/// 仅测试模式接受的中途故障注入开关；生产模式永远返回 False，不提供故障入口。
function TriggerTestFault(): Boolean;
begin
  Result := TestMode and (TestFault = 'mid-install');
end;

/// 初始化时解析模式、测试数据与测试专用故障参数；{app} 安全检查留到 PrepareToInstall。
function InitializeSetup(): Boolean;
begin
  TestMode := ExpandConstant('{param:TESTMODE|0}') = '1';
  TestDataRel := Trim(ExpandConstant('{param:TESTDATA|}'));
  TestFault := '';
  if TestMode then
    TestFault := Trim(ExpandConstant('{param:TESTFAULT|}'));
  UpgradeBackupActive := False;
  InstallFinishedOk := False;
  TestTempRootUsed := '';
  TestRootPath := '';
  TestRootId := '';
  TestRootCreatedHere := False;
  ParsedTestTemp := '';
  ParsedTestRoot := '';
  ParsedTestId := '';
  Log('Runba setup initialize; testMode=' + IntToStr(Ord(TestMode)) + ' testFault=' + TestFault +
      ' version={#Version} arch={#Arch}');
  Result := True;
end;

/// 备份单个已存在的受跟踪安装文件；备份目录由安装事务持有，用于失败时恢复旧版本。
function BackupTrackedFile(const AppDir, BackupDir, Name: String): Boolean;
var
  Source, Destination: String;
begin
  Result := True;
  Source := AddBackslash(AppDir) + Name;
  Destination := AddBackslash(BackupDir) + Name;
  if FileExists(Source) then
  begin
    if not CopyFile(Source, Destination, False) then
      Result := False;
  end;
end;

/// 升级前备份现有安装文件；备份失败时拒绝安装，不修改任何目标文件。
function CreateUpgradeBackup(const AppDir: String): Boolean;
var
  BackupDir, MarkerPath: String;
begin
  Result := True;
  UpgradeBackupActive := False;
  if (not FileExists(AddBackslash(AppDir) + 'unins000.exe')) and
     (not FileExists(AddBackslash(AppDir) + 'runba.exe')) then
    Exit;
  BackupDir := ExpandConstant('{tmp}\runba-upgrade-backup');
  if DirExists(BackupDir) then
    DelTree(BackupDir, True, True, True);
  if not ForceDirectories(BackupDir) then
  begin
    Result := False;
    Exit;
  end;
  MarkerPath := BackupDir;
  if not (BackupTrackedFile(AppDir, BackupDir, 'runba.exe') and
          BackupTrackedFile(AppDir, BackupDir, 'runba-script-worker.exe') and
          BackupTrackedFile(AppDir, BackupDir, 'runba-plugin-host.exe') and
          BackupTrackedFile(AppDir, BackupDir, 'README.txt') and
          BackupTrackedFile(AppDir, BackupDir, 'Runba.ico') and
          BackupTrackedFile(AppDir, BackupDir, '.runba-install-mode') and
          BackupTrackedFile(AppDir, BackupDir, 'unins000.dat') and
          BackupTrackedFile(AppDir, BackupDir, 'unins000.exe')) then
  begin
    DelTree(BackupDir, True, True, True);
    Result := False;
    Exit;
  end;
  UpgradeBackupDir := BackupDir;
  UpgradeAppDir := AppDir;
  UpgradeBackupActive := True;
  Log('Upgrade backup prepared in isolated TEMP: ' + BackupDir);
end;

/// 恢复单个受跟踪文件：备份存在则覆盖恢复，备份不存在则说明旧版本原本没有该文件，删除新产物。
function RestoreTrackedFile(const AppDir, BackupDir, Name: String): Boolean;
var
  Backup, Target: String;
begin
  Result := True;
  Backup := AddBackslash(BackupDir) + Name;
  Target := AddBackslash(AppDir) + Name;
  if FileExists(Backup) then
  begin
    if not CopyFile(Backup, Target, False) then
      Result := False;
  end
  else if FileExists(Target) then
  begin
    if not DeleteFile(Target) then
      Result := False;
  end;
end;

/// 安装中止或失败时用升级前备份恢复旧版本二进制、卸载器与安装模式证明，保证旧安装可用。
procedure RestoreUpgradeBackup();
var
  Ok: Boolean;
begin
  if not UpgradeBackupActive then
    Exit;
  UpgradeBackupActive := False;
  if not InstallFinishedOk then
  begin
    Log('Upgrade did not finish; restoring previous installation from backup');
    ForceDirectories(UpgradeAppDir);
    Ok := RestoreTrackedFile(UpgradeAppDir, UpgradeBackupDir, 'runba.exe') and
          RestoreTrackedFile(UpgradeAppDir, UpgradeBackupDir, 'runba-script-worker.exe') and
          RestoreTrackedFile(UpgradeAppDir, UpgradeBackupDir, 'runba-plugin-host.exe') and
          RestoreTrackedFile(UpgradeAppDir, UpgradeBackupDir, 'README.txt') and
          RestoreTrackedFile(UpgradeAppDir, UpgradeBackupDir, 'Runba.ico') and
          RestoreTrackedFile(UpgradeAppDir, UpgradeBackupDir, '.runba-install-mode') and
          RestoreTrackedFile(UpgradeAppDir, UpgradeBackupDir, 'unins000.dat') and
          RestoreTrackedFile(UpgradeAppDir, UpgradeBackupDir, 'unins000.exe');
    if Ok then
      Log('Previous installation restored from backup')
    else
      Log('Upgrade restore completed with errors; backup retained until TEMP cleanup');
    if Ok then
      DelTree(UpgradeBackupDir, True, True, True);
  end
  else if DirExists(UpgradeBackupDir) then
    DelTree(UpgradeBackupDir, True, True, True);
end;

/// 安装失败时清理本次新建的专属测试隔离根（仅当根与标识仍完整绑定）；复用旧根时不删除。
procedure CleanupCreatedTestRoot();
begin
  if TestMode and TestRootCreatedHere and (TestRootPath <> '') and
     ValidateBoundIsolationRoot(TestRootPath, TestRootId) then
  begin
    DelTree(TestRootPath, True, True, True);
    Log('Removed newly created test isolation root after failed install: ' + TestRootPath);
  end;
  TestRootCreatedHere := False;
end;

/// 安装成功结束时标记成功并清理升级备份；中途失败不会走到 ssDone，由 DeinitializeSetup 恢复旧安装。
procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssDone then
  begin
    InstallFinishedOk := True;
    TestRootCreatedHere := False;
    if UpgradeBackupActive and DirExists(UpgradeBackupDir) then
      DelTree(UpgradeBackupDir, True, True, True);
    UpgradeBackupActive := False;
  end;
end;

/// Setup 终止前执行升级备份恢复钩子；成功安装已在 ssDone 清理备份，异常中止则恢复旧版本并清理新建测试根。
procedure DeinitializeSetup();
begin
  RestoreUpgradeBackup();
  if not InstallFinishedOk then
    CleanupCreatedTestRoot();
end;

/// 测试模式跳过附加任务页，避免用户误以为隔离测试会创建快捷方式。
function ShouldSkipPage(PageID: Integer): Boolean;
begin
  Result := TestMode and (PageID = wpSelectTasks);
end;

/// 安装前预检目录、测试数据、VCRUNTIME、祖先阻挡、目标占用并生成测试证明暂存文件；失败不写入目标目录。
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  AppDir, Err, ProofPath: String;
  InstallTemp, NewRoot, NewId, ExistingDataRel, ProofStatus: String;
begin
  Result := '';
  AppDir := NormalizePath(ExpandConstant('{app}'));
  Err := ValidateInstallDir(AppDir, TestMode);
  if Err <> '' then
  begin
    Result := Err;
    Exit;
  end;
  if TestMode and (not IsSafeRelativeSubdir(TestDataRel)) then
  begin
    Result := CustomMessage('InvalidTestData');
    Exit;
  end;
  // 测试模式独占模拟开关仅用于隔离负测，验证缺失 VCRUNTIME 时提示官方下载；真实模式忽略该参数。
  if (TestMode and (ExpandConstant('{param:SIMULATEMISSINGVCRUNTIME|0}') = '1')) or MissingVcruntime140() then
  begin
    Log('VCRUNTIME140.dll missing; official Microsoft download page: https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist');
    Result := CustomMessage('MissingVcruntime');
    Exit;
  end;
  if FileExists(AppDir) then
  begin
    Result := FmtMessage(CustomMessage('TargetConflict'), [AppDir]);
    Exit;
  end;
  Err := CheckAncestorsNotFiles(AppDir);
  if Err <> '' then
  begin
    Result := Err;
    Exit;
  end;
  Err := CheckTargetWritable(AddBackslash(AppDir) + 'runba.exe');
  if Err <> '' then
  begin
    Result := Err;
    Exit;
  end;
  Err := CheckTargetWritable(AddBackslash(AppDir) + 'runba-script-worker.exe');
  if Err <> '' then
  begin
    Result := Err;
    Exit;
  end;
  Err := CheckTargetWritable(AddBackslash(AppDir) + 'runba-plugin-host.exe');
  if Err <> '' then
  begin
    Result := Err;
    Exit;
  end;
  Err := CheckTargetWritable(AddBackslash(AppDir) + 'README.txt');
  if Err <> '' then
  begin
    Result := Err;
    Exit;
  end;
  Err := CheckTargetWritable(AddBackslash(AppDir) + 'Runba.ico');
  if Err <> '' then
  begin
    Result := Err;
    Exit;
  end;
  Err := CheckTargetWritable(AddBackslash(AppDir) + '.runba-install-mode');
  if Err <> '' then
  begin
    Result := Err;
    Exit;
  end;
  if not CreateUpgradeBackup(AppDir) then
  begin
    Result := CustomMessage('UpgradeBackupFailed');
    Exit;
  end;
  if TestMode then
  begin
    InstallTemp := GetTestRoot();
    if (InstallTemp = '') or (not IsAbsoluteDrivePath(InstallTemp)) or
       IsUnsafeIsolationPath(InstallTemp) or HasReparseComponent(InstallTemp) or
       (not DirExists(InstallTemp)) then
    begin
      RestoreUpgradeBackup();
      Result := CustomMessage('TestDirNotInTemp');
      Exit;
    end;
    TestTempRootUsed := '';
    TestRootPath := '';
    TestRootId := '';
    TestRootCreatedHere := False;
    ExistingDataRel := '';
    ProofStatus := ReadModeProof(AppDir, ExistingDataRel);
    // 升级时如已有有效测试证明且绑定同一安装时 TEMP/TESTDATA，则复用原扩展根以保留数据；否则创建新专属根。
    if (ProofStatus = 'TEST') and (CompareText(NormalizePath(ParsedTestTemp), InstallTemp) = 0) and
       (ExistingDataRel = TestDataRel) and ValidateBoundIsolationRoot(ParsedTestRoot, ParsedTestId) then
    begin
      TestTempRootUsed := NormalizePath(ParsedTestTemp);
      TestRootPath := NormalizePath(ParsedTestRoot);
      TestRootId := ParsedTestId;
      TestRootCreatedHere := False;
      Log('Reusing bound test isolation root: ' + TestRootPath + ' id=' + TestRootId);
    end
    else
    begin
      if not CreateDedicatedTestRoot(InstallTemp, NewRoot, NewId) then
      begin
        RestoreUpgradeBackup();
        Result := CustomMessage('IsolationRootFailed');
        Exit;
      end;
      TestTempRootUsed := InstallTemp;
      TestRootPath := NewRoot;
      TestRootId := NewId;
      TestRootCreatedHere := True;
    end;
    ProofPath := ExpandConstant('{tmp}\runba-mode-proof.txt');
    DeleteFile(ProofPath);
    if (not WriteTestProofFile(ProofPath)) or (not IsRegularSmallFile(ProofPath, 4096)) or
       (not TestProofFileMatches(ProofPath)) then
    begin
      DeleteFile(ProofPath);
      if TestRootCreatedHere then
        CleanupCreatedTestRoot();
      RestoreUpgradeBackup();
      Result := CustomMessage('ProofWriteFailed');
      Exit;
    end;
    Log('Test mode proof staged in TEMP; TESTTEMP=' + TestTempRootUsed + ' TESTROOT=' + TestRootPath +
        ' TESTID=' + TestRootId + ' TESTDATA=' + TestDataRel);
  end;
  Log('Preparation checks passed for ' + AppDir);
end;

/// 检查已安装可执行文件是否被占用；卸载前与安装预检复用同一独占打开策略。
function CheckInstalledFilesUnlocked(const AppDir: String): String;
var
  Err: String;
begin
  Result := '';
  Err := CheckTargetWritable(AddBackslash(AppDir) + 'runba.exe');
  if Err <> '' then
  begin
    Result := Err;
    Exit;
  end;
  Err := CheckTargetWritable(AddBackslash(AppDir) + 'runba-script-worker.exe');
  if Err <> '' then
  begin
    Result := Err;
    Exit;
  end;
  Err := CheckTargetWritable(AddBackslash(AppDir) + 'runba-plugin-host.exe');
  if Err <> '' then
  begin
    Result := Err;
    Exit;
  end;
end;

/// 卸载前验证安装模式证明与参数一致；测试模式只信任安装时绑定的专属隔离根/标识，绝不用当前 TEMP 决定目标。
function InitializeUninstall(): Boolean;
var
  AppDir, TestParam, ClearParam, ProofState, Err: String;
  BoundTemp, BoundRoot, BoundId: String;
begin
  Result := True;
  AppDir := NormalizePath(ExpandConstant('{app}'));
  TestParam := ExpandConstant('{param:TESTMODE|0}');
  ClearParam := ExpandConstant('{param:CLEARDATA|0}');
  UninstallTestMode := False;
  UninstallTestDataRel := '';
  UninstallClearData := False;
  UninstallDataClearAllowed := False;
  UninstallTestRoot := '';
  UninstallTestTemp := '';
  UninstallTestId := '';
  ProofState := ReadModeProof(AppDir, UninstallTestDataRel);
  Log('Uninstall initialize; app=' + AppDir + ' testParam=' + TestParam + ' clearParam=' + ClearParam +
      ' proof=' + ProofState + ' silent=' + IntToStr(Ord(IsSilentMode)));

  if TestParam = '1' then
  begin
    if ProofState <> 'TEST' then
    begin
      Log('Uninstall aborted: test mode requires valid bound TEST proof (got ' + ProofState + ')');
      if not IsSilentMode() then
        MsgBox(CustomMessage('InvalidInstallProof'), mbError, MB_OK);
      Result := False;
      Exit;
    end;
    BoundTemp := NormalizePath(ParsedTestTemp);
    BoundRoot := NormalizePath(ParsedTestRoot);
    BoundId := ParsedTestId;
    if (BoundTemp = '') or (BoundRoot = '') or (BoundId = '') or
       (not IsAbsoluteDrivePath(BoundTemp)) or (not IsAbsoluteDrivePath(BoundRoot)) or
       IsUnsafeIsolationPath(BoundTemp) or HasParentComponent(BoundTemp) then
    begin
      Log('Uninstall aborted: bound test TEMP/root invalid or unsafe');
      if not IsSilentMode() then
        MsgBox(CustomMessage('InvalidInstallProof'), mbError, MB_OK);
      Result := False;
      Exit;
    end;
    if not ValidateBoundIsolationRoot(BoundRoot, BoundId) then
    begin
      Log('Uninstall aborted: bound isolation root/identity invalid');
      if not IsSilentMode() then
        MsgBox(CustomMessage('InvalidInstallProof'), mbError, MB_OK);
      Result := False;
      Exit;
    end;
    if (not IsUnderPath(AppDir, BoundTemp)) or HasParentComponent(AppDir) or
       IsUnsafeIsolationPath(AppDir) or HasReparseComponent(AppDir) or
       SameOrUnderPath(AppDir, BoundRoot) or SameOrUnderPath(BoundRoot, AppDir) then
    begin
      Log('Uninstall aborted: app dir is outside bound install-time TEMP or overlaps bound isolation root');
      if not IsSilentMode() then
        MsgBox(CustomMessage('InvalidInstallProof'), mbError, MB_OK);
      Result := False;
      Exit;
    end;
    UninstallTestMode := True;
    UninstallTestRoot := BoundRoot;
    UninstallTestTemp := BoundTemp;
    UninstallTestId := BoundId;
    UninstallDataClearAllowed := True;
    UninstallClearData := ClearParam = '1';
  end
  else
  begin
    if ProofState = 'INSTALLED' then
    begin
      UninstallDataClearAllowed := True;
      if ClearParam = '1' then
        UninstallClearData := True;
    end
    else
    begin
      Log('Data cleanup refused: INSTALLED proof missing/invalid/conflicting (got ' + ProofState + ')');
      UninstallDataClearAllowed := False;
      UninstallClearData := False;
    end;
  end;

  Err := CheckInstalledFilesUnlocked(AppDir);
  if Err <> '' then
  begin
    if not IsSilentMode() then
      MsgBox(FmtMessage(CustomMessage('UninstallLocked'), [Err]), mbError, MB_OK);
    Log('Uninstall aborted: ' + Err);
    Result := False;
    Exit;
  end;
end;

/// 卸载阶段按用户意愿清理数据：仅在有可靠安装模式证明且目标路径无重解析点时执行，否则整次拒绝。
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Base, Dir1, Dir2, TestRoot, TestTemp: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    if (not UninstallTestMode) and UninstallDataClearAllowed and (not UninstallClearData) and
       (not IsSilentMode()) then
    begin
      if MsgBox(CustomMessage('DataPrompt'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
        UninstallClearData := True;
    end;
  end
  else if CurUninstallStep = usPostUninstall then
  begin
    if not UninstallClearData then
    begin
      Log('User data preserved by uninstall');
      Exit;
    end;
    if not UninstallDataClearAllowed then
    begin
      Log('Data cleanup refused: no valid installation mode proof');
      Exit;
    end;
    if UninstallTestMode then
    begin
      if not IsSafeRelativeSubdir(UninstallTestDataRel) then
      begin
        Log('Data cleanup refused: invalid TESTDATA in bound test proof');
        Exit;
      end;
      TestRoot := NormalizePath(UninstallTestRoot);
      TestTemp := NormalizePath(UninstallTestTemp);
      if (TestRoot = '') or (TestTemp = '') or (not IsAbsoluteDrivePath(TestRoot)) or
         (not IsAbsoluteDrivePath(TestTemp)) or IsUnsafeIsolationPath(TestRoot) or
         IsUnsafeIsolationPath(TestTemp) or (CompareText(ExtractFileDir(TestRoot), TestTemp) <> 0) then
      begin
        Log('Data cleanup refused: bound isolated root/TEMP invalid or unsafe');
        Exit;
      end;
      if not ValidateBoundIsolationRoot(TestRoot, UninstallTestId) then
      begin
        Log('Data cleanup refused: bound isolation root identity missing/invalid/conflicting');
        Exit;
      end;
      Base := NormalizePath(AddBackslash(TestRoot) + UninstallTestDataRel);
      if (not IsUnderPath(Base, TestRoot)) or IsUnsafeIsolationPath(Base) or HasReparseComponent(Base) then
      begin
        Log('Data cleanup refused: test data path escaped bound root or contains reparse point');
        Exit;
      end;
      Dir1 := AddBackslash(Base) + 'Roaming\Runba';
      Dir2 := AddBackslash(Base) + 'Local\Runba';
      DeleteSafeRunbaDirs(Dir1, Dir2);
    end
    else
    begin
      Dir1 := AddBackslash(NormalizePath(ExpandConstant('{userappdata}'))) + 'Runba';
      Dir2 := AddBackslash(NormalizePath(ExpandConstant('{localappdata}'))) + 'Runba';
      DeleteSafeRunbaDirs(Dir1, Dir2);
    end;
  end;
end;
