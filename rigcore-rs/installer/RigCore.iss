; RigCore Windows Installer Script (Inno Setup 6)
; Compiles to: ..\dist\RigCore-Setup-1.0.0-x64.exe

#define AppName "RigCore"
#define AppVersion "1.0.0"
#define AppPublisher "RigCore"
#define AppExeName "RigCore.exe"
#define AppIdGuid "{{7B6F3E1A-9D42-4C8B-A1E5-3F8C2D6E4A10}}"

[Setup]
AppId={#AppIdGuid}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
AppMutex=Global\RigCore_SingleInstance
SetupIconFile=assets\rigcore.ico
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#AppName}
WizardStyle=modern
Compression=lzma2/ultra64
SolidCompression=yes
CloseApplications=yes
RestartApplications=no
OutputDir=..\dist
OutputBaseFilename=RigCore-Setup-{#AppVersion}-x64
VersionInfoVersion={#AppVersion}.0
VersionInfoCompany={#AppPublisher}
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}
VersionInfoDescription={#AppName} Setup

[Languages]
; Note: Vietnamese.isl is not bundled in this Inno Setup 6 installation.
; If added later to Inno Setup Languages\, uncomment below and save this file as UTF-8 with BOM.
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "autostart"; Description: "Auto-start {#AppName} with Windows (Admin Task Scheduler, --minimized)"; GroupDescription: "Startup & Cleanup:"
Name: "cleanlegacy"; Description: "Remove legacy startup tasks (JonsboUnifiedRS, MoonCenter_FanSync_Logon, MoonCenter_FanSync_Resume)"; GroupDescription: "Startup & Cleanup:"

[Files]
Source: "..\dist\RigCore\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\dist\RigCore\dll\*"; DestDir: "{app}\dll"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Run]
; Note: Inno Setup unescapes "" -> " inside quoted Parameters, and \ is literal.
; schtasks.exe receives: /TR "\"C:\Program Files\RigCore\RigCore.exe\" --minimized"
; so the registered task action is literally: "C:\Program Files\RigCore\RigCore.exe" --minimized
Filename: "{sys}\schtasks.exe"; Parameters: "/Create /TN ""{#AppName}"" /TR ""\""{app}\{#AppExeName}\"" --minimized"" /SC ONLOGON /RL HIGHEST /F"; StatusMsg: "Registering {#AppName} startup task..."; Flags: runhidden waituntilterminated; Tasks: autostart

; Clean up legacy scheduled tasks (non-zero exit codes when absent are ignored)
Filename: "{sys}\schtasks.exe"; Parameters: "/Delete /TN ""JonsboUnifiedRS"" /F"; StatusMsg: "Removing legacy startup tasks..."; Flags: runhidden waituntilterminated; Tasks: cleanlegacy
Filename: "{sys}\schtasks.exe"; Parameters: "/Delete /TN ""MoonCenter_FanSync_Logon"" /F"; Flags: runhidden waituntilterminated; Tasks: cleanlegacy
Filename: "{sys}\schtasks.exe"; Parameters: "/Delete /TN ""MoonCenter_FanSync_Resume"" /F"; Flags: runhidden waituntilterminated; Tasks: cleanlegacy

; Post-install launch option (runascurrentuser keeps Setup's elevated token; RigCore embeds requireAdministrator)
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent runascurrentuser

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM {#AppExeName}"; Flags: runhidden waituntilterminated; RunOnceId: "KillRigCore"
Filename: "{sys}\schtasks.exe"; Parameters: "/Delete /TN ""{#AppName}"" /F"; Flags: runhidden waituntilterminated; RunOnceId: "DeleteRigCoreTask"

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  { Stop running RigCore or legacy jonsbo-unified processes so upgrades never hit locked binaries. }
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM RigCore.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM jonsbo-unified.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(600);
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and (not WizardSilent) then
  begin
    if (not FileExists(ExpandConstant('{commonpf}\PawnIO\PawnIOLib.dll'))) and
       (not FileExists('C:\Program Files\PawnIO\PawnIOLib.dll')) then
    begin
      MsgBox(
        'PawnIO was not detected on this system.' + #13#10 + #13#10 +
        'RigCore requires the PawnIO driver (https://pawnio.eu) for SuperIO Fan Control and RAM SMBus RGB.' + #13#10 +
        'LCD monitoring and other features will still work, and you can install PawnIO at any time.',
        mbInformation,
        MB_OK
      );
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
begin
  if (CurUninstallStep = usPostUninstall) and (not UninstallSilent) then
  begin
    DataDir := ExpandConstant('{localappdata}\RigCore');
    if DirExists(DataDir) then
    begin
      if MsgBox(
           'Do you also want to delete saved RigCore settings, fan profiles, and themes?' + #13#10 + #13#10 +
           DataDir,
           mbConfirmation,
           MB_YESNO or MB_DEFBUTTON2
         ) = IDYES then
      begin
        DelTree(DataDir, True, True, True);
      end;
    end;
  end;
end;
