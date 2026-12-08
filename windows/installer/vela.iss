; Vela Host for Windows 10/11 - Inno Setup 6 Installer Script
; Per-user, non-admin by default ({localappdata}\Programs\Vela).
; Override defaults via ISCC /D flags, e.g.:
;   iscc /DMyAppVersion=0.1.0 /DMySourceExe=..\target\release\vela-win.exe /DMyOutputDir=..\dist vela.iss

#ifndef MyAppVersion
  #define MyAppVersion "0.3.0"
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
en.UninstallVela=Uninstall Vela
en.WebView2MissingLine1=Microsoft Edge WebView2 Evergreen Runtime was not detected on this system.
en.WebView2MissingLine2=Vela uses WebView2 to display its pairing QR and Settings UI. Installation will proceed normally, and you can install WebView2 afterwards via:

zh_Hans.StartupGroup=启动项：
zh_Hans.LaunchOnLogin=登录 Windows 时自动启动 Vela Host
zh_Hans.UninstallVela=卸载 Vela
zh_Hans.WebView2MissingLine1=未检测到 Microsoft Edge WebView2 Evergreen 运行时。
zh_Hans.WebView2MissingLine2=Vela 需要 WebView2 运行时来显示配对二维码与设置界面。安装将继续进行，完成后你可运行以下命令安装：

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "launchonlogin"; Description: "{cm:LaunchOnLogin}"; GroupDescription: "{cm:StartupGroup}"; Flags: checkedonce

[Files]
Source: "{#MySourceExe}"; DestDir: "{app}"; DestName: "vela-win.exe"; Flags: ignoreversion

[Icons]
Name: "{group}\Vela Host"; Filename: "{app}\vela-win.exe"; WorkingDir: "{app}"; IconFilename: "{app}\vela-win.exe"
Name: "{group}\{cm:UninstallVela}"; Filename: "{uninstallexe}"
Name: "{userdesktop}\Vela Host"; Filename: "{app}\vela-win.exe"; WorkingDir: "{app}"; IconFilename: "{app}\vela-win.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Vela"; ValueData: """{app}\vela-win.exe"" --background"; Flags: uninsdeletevalue createvalueifdoesntexist; Tasks: launchonlogin

[Run]
Filename: "{app}\vela-win.exe"; Description: "{cm:LaunchProgram,Vela Host}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; Clean up staging files in {app} while preserving user config & TLS certs in %APPDATA%\Vela.
Type: files; Name: "{app}\*.log"
Type: files; Name: "{app}\*.tmp"
Type: files; Name: "{app}\*.old"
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
