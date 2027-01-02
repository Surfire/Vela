; Vela Host for Windows 10/11 - Inno Setup 6 Installer Script
; Per-user, non-admin by default ({localappdata}\Programs\Vela).
; When the optional Windows Service task is selected, `{app}\vela-win.exe --install-service`
; runs elevated (`Verb: runas`) and stages a read-only copy into `%ProgramFiles%\Vela\vela-win.exe`
; with locked-down ACLs (SYSTEM/Administrators full, Users read-execute) so the LocalSystem
; service NEVER executes from user-writable `{localappdata}\Programs\Vela`.
; Override defaults via ISCC /D flags, e.g.:
;   iscc /DMyAppVersion=0.5.0 /DMySourceExe=..\target\release\vela-win.exe /DMyOutputDir=..\dist vela.iss

#ifndef MyAppVersion
  #define MyAppVersion "0.9.1-rc.1"
#endif

#ifndef MySourceExe
  #define MySourceExe "..\target\release\vela-win.exe"
#endif

#ifndef MyOutputDir
  #define MyOutputDir "..\dist"
#endif

[Setup]
AppId={{7E82D2B4-3C1A-49E1-8B59-9C0F2A4D61E0}}
AppName=Vela
AppVersion={#MyAppVersion}
AppVerName=Vela {#MyAppVersion}
AppPublisher=Surfire
AppPublisherURL=https://github.com/Surfire/Vela
AppSupportURL=https://github.com/Surfire/Vela/issues
AppUpdatesURL=https://github.com/Surfire/Vela/releases
DefaultDirName={localappdata}\Programs\Vela
DefaultGroupName=Vela
AllowNoIcons=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=commandline dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayIcon={app}\vela-win.exe
UninstallDisplayName=Vela Host
SetupIconFile=..\assets\vela.ico
OutputDir={#MyOutputDir}
OutputBaseFilename=Vela-{#MyAppVersion}-win64-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
LanguageDetectionMethod=uilanguage
ShowLanguageDialog=no
AppMutex=Local\VelaWinHost
CloseApplications=yes
CloseApplicationsFilter=vela-win.exe
RestartApplications=yes

[Languages]
; English is the automatic fallback; ChineseSimplified.isl is vendored from jrsoftware/issrc
; so Inno Setup 6 compiles cleanly offline on GitHub Actions windows-latest and local builds.
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "zh_Hans"; MessagesFile: "languages\ChineseSimplified.isl"

[CustomMessages]
en.StartupGroup=Startup:
en.LaunchOnLogin=Launch Vela Host automatically when signing in to Windows
en.ServiceGroup=System Integration:
en.InstallService=Install Vela System Service (remote lock-screen unlock & Admin/UAC control)
en.InstallingService=Installing Vela System Service...
en.VddGuideTask=Open MTT Virtual Display Driver download page for adaptive virtual screen
en.UninstallVela=Uninstall Vela
en.WebView2MissingLine1=Microsoft Edge WebView2 Evergreen Runtime was not detected on this system.
en.WebView2MissingLine2=Vela uses WebView2 to display its pairing QR and Settings UI. Installation will proceed normally, and you can install WebView2 afterwards via:

zh_Hans.StartupGroup=启动项：
zh_Hans.LaunchOnLogin=登录 Windows 时自动启动 Vela Host
zh_Hans.ServiceGroup=系统集成：
zh_Hans.InstallService=安装 Vela 系统服务（支持远程锁屏解锁与管理员/UAC 窗口控制）
zh_Hans.InstallingService=正在安装 Vela 系统服务...
zh_Hans.VddGuideTask=打开 MTT 虚拟显示器驱动 (Virtual Display Driver) 下载页以启用自适应虚拟屏
zh_Hans.UninstallVela=卸载 Vela
zh_Hans.WebView2MissingLine1=未检测到 Microsoft Edge WebView2 Evergreen 运行时。
zh_Hans.WebView2MissingLine2=Vela 需要 WebView2 运行时来显示配对二维码与设置界面。安装将继续进行，完成后你可运行以下命令安装：

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "launchonlogin"; Description: "{cm:LaunchOnLogin}"; GroupDescription: "{cm:StartupGroup}"; Flags: checkedonce
Name: "installservice"; Description: "{cm:InstallService}"; GroupDescription: "{cm:ServiceGroup}"; Flags: checkedonce
Name: "vddguide"; Description: "{cm:VddGuideTask}"; GroupDescription: "{cm:ServiceGroup}"; Flags: unchecked

[Files]
Source: "{#MySourceExe}"; DestDir: "{app}"; DestName: "vela-win.exe"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}\Licenses"; Flags: ignoreversion
Source: "..\..\LICENSE-MIT"; DestDir: "{app}\Licenses"; Flags: ignoreversion
Source: "..\..\THIRD_PARTY.md"; DestDir: "{app}\Licenses"; Flags: ignoreversion
Source: "..\..\SOURCE.md"; DestDir: "{app}\Licenses"; Flags: ignoreversion

[Icons]
Name: "{group}\Vela Host"; Filename: "{app}\vela-win.exe"; WorkingDir: "{app}"; IconFilename: "{app}\vela-win.exe"
Name: "{group}\{cm:UninstallVela}"; Filename: "{uninstallexe}"
Name: "{userdesktop}\Vela Host"; Filename: "{app}\vela-win.exe"; WorkingDir: "{app}"; IconFilename: "{app}\vela-win.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Vela"; ValueData: """{app}\vela-win.exe"" --background"; Flags: uninsdeletevalue createvalueifdoesntexist; Tasks: launchonlogin

[Run]
; Elevated `--install-service` stages `vela-win.exe` into `%ProgramFiles%\Vela\vela-win.exe` with
; restricted ACLs and registers `VelaHostService` exclusively against that protected path.
; Runs whenever the user selected `installservice` OR `VelaHostService` is already installed
; (so upgrades never leave `%ProgramFiles%\Vela\vela-win.exe` on a stale binary).
; When Setup is already elevated (`IsAdmin()`), execute directly without `Verb: runas` so silent
; or pre-elevated runs never trigger a redundant ShellExecute UAC prompt.
Filename: "{app}\vela-win.exe"; Parameters: "--install-service"; StatusMsg: "{cm:InstallingService}"; Flags: runhidden waituntilterminated; Check: ShouldInstallOrUpgradeServiceDirect
Filename: "{app}\vela-win.exe"; Parameters: "--install-service"; StatusMsg: "{cm:InstallingService}"; Flags: runhidden waituntilterminated shellexec; Verb: runas; Check: ShouldInstallOrUpgradeServiceRunAs
Filename: "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases"; Flags: shellexec nowait skipifsilent; Tasks: vddguide
Filename: "{app}\vela-win.exe"; Description: "{cm:LaunchProgram,Vela Host}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Stops/deletes `VelaHostService`, removes firewall rule, and cleans up `%ProgramFiles%\Vela\vela-win.exe`.
Filename: "{app}\vela-win.exe"; Parameters: "--uninstall-service"; RunOnceId: "UninstallVelaHostService"; Flags: runhidden waituntilterminated shellexec; Verb: runas; Check: IsVelaServiceInstalled

[UninstallDelete]
; Clean up staging files in {app} while preserving user config & TLS certs in %APPDATA%\Vela.
Type: files; Name: "{app}\*.log"
Type: files; Name: "{app}\*.tmp"
Type: files; Name: "{app}\*.old"
Type: dirifempty; Name: "{app}\Licenses"
Type: dirifempty; Name: "{app}"

[Code]
const
  WebView2ClientGuid = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';

function IsValidWebView2Version(Version: String): Boolean;
var
  Trimmed: String;
begin
  Trimmed := Trim(Version);
  Result := (Trimmed <> '') and (Trimmed <> '0.0.0.0');
end;

function IsWebView2Installed(): Boolean;
var
  Version: String;
  SubKeyWow64: String;
  SubKeyClient: String;
begin
  Result := False;
  Version := '';
  SubKeyWow64 := 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\' + WebView2ClientGuid;
  SubKeyClient := 'Software\Microsoft\EdgeUpdate\Clients\' + WebView2ClientGuid;

  if RegQueryStringValue(HKLM, SubKeyWow64, 'pv', Version) and IsValidWebView2Version(Version) then
  begin
    Result := True;
    Exit;
  end;

  if RegQueryStringValue(HKCU, SubKeyClient, 'pv', Version) and IsValidWebView2Version(Version) then
  begin
    Result := True;
    Exit;
  end;

  if RegQueryStringValue(HKLM32, 'SOFTWARE\Microsoft\EdgeUpdate\Clients\' + WebView2ClientGuid, 'pv', Version) and IsValidWebView2Version(Version) then
  begin
    Result := True;
    Exit;
  end;
end;

function IsVelaServiceInstalled(): Boolean;
begin
  Result := RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\VelaHostService');
end;

function ShouldInstallOrUpgradeService(): Boolean;
begin
  Result := WizardIsTaskSelected('installservice') or IsVelaServiceInstalled();
end;

function ShouldInstallOrUpgradeServiceDirect(): Boolean;
begin
  Result := ShouldInstallOrUpgradeService() and IsAdmin();
end;

function ShouldInstallOrUpgradeServiceRunAs(): Boolean;
begin
  Result := ShouldInstallOrUpgradeService() and (not IsAdmin());
end;

function IsLegacyServiceLockingAppDir(): Boolean;
var
  ImagePath: String;
  AppExePath: String;
begin
  Result := False;
  if not RegQueryStringValue(HKLM, 'SYSTEM\CurrentControlSet\Services\VelaHostService', 'ImagePath', ImagePath) then
    Exit;
  AppExePath := Lowercase(ExpandConstant('{app}\vela-win.exe'));
  Result := Pos(AppExePath, Lowercase(ImagePath)) > 0;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  PsArgs: String;
  ResultCode: Integer;
begin
  Result := '';
  // Legacy v0.3.0 registered `VelaHostService` directly against `{localappdata}\Programs\Vela\vela-win.exe`.
  // Because `LocalSystem` services cannot be closed by Inno Setup's unprivileged `CloseApplications`,
  // stop the legacy service elevated before `[Files]` attempts to overwrite `{app}\vela-win.exe`.
  if IsLegacyServiceLockingAppDir() then
  begin
    PsArgs :=
      '-NoProfile -NonInteractive -WindowStyle Hidden -Command "' +
      'Stop-Service -Name VelaHostService -Force -ErrorAction SilentlyContinue; ' +
      '$deadline = (Get-Date).AddSeconds(10); ' +
      'while ((Get-Date) -lt $deadline) { ' +
      '  $svc = Get-Service -Name VelaHostService -ErrorAction SilentlyContinue; ' +
      '  if (-not $svc -or $svc.Status -eq ''Stopped'') { break }; ' +
      '  Start-Sleep -Milliseconds 250 ' +
      '}"';
    if IsAdmin() then
      Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'), PsArgs, '', SW_HIDE, ewWaitUntilTerminated, ResultCode)
    else
      ShellExec('runas', ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'), PsArgs, '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  end;
end;

function InitializeSetup(): Boolean;
begin
  Result := True;
  if (not WizardSilent()) and (not IsWebView2Installed()) then
  begin
    SuppressibleMsgBox(
      CustomMessage('WebView2MissingLine1') + #13#10 + #13#10 +
      CustomMessage('WebView2MissingLine2') + #13#10 +
      '  winget install Microsoft.EdgeWebView2Runtime',
      mbInformation,
      MB_OK,
      IDOK
    );
  end;
end;
