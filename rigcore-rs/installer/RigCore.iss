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
const
  PawnIODownloadUrl = 'https://pawnio.eu';

function FileExists64(const FileName: String): Boolean;
var
  OldRedir: Boolean;
begin
  if IsWin64 then
  begin
    OldRedir := EnableFsRedirection(False);
    try
      Result := FileExists(FileName);
    finally
      EnableFsRedirection(OldRedir);
    end;
  end
  else
    Result := FileExists(FileName);
end;

function CheckServiceEnabled(const ServiceName: String; out Detail: String): Boolean;
var
  RootKey: Integer;
  SubKey: String;
  StartVal: Cardinal;
begin
  if IsWin64 then
    RootKey := HKLM64
  else
    RootKey := HKLM;

  SubKey := 'SYSTEM\CurrentControlSet\Services\' + ServiceName;
  if not RegKeyExists(RootKey, SubKey) then
  begin
    Detail := 'service not registered';
    Result := False;
    Exit;
  end;

  if not RegQueryDWordValue(RootKey, SubKey, 'Start', StartVal) then
  begin
    Detail := 'missing Start value in registry';
    Result := False;
    Exit;
  end;

  if StartVal = 4 then
  begin
    Detail := 'service is Disabled (Start=4)';
    Result := False;
    Exit;
  end;

  if StartVal > 4 then
  begin
    Detail := 'unexpected Start value (' + IntToStr(StartVal) + ')';
    Result := False;
    Exit;
  end;

  Detail := 'Start=' + IntToStr(StartVal);
  Result := True;
end;

function InitializeSetup(): Boolean;
var
  PawnIOLibOk: Boolean;
  PawnIOSysOk: Boolean;
  PawnIOServiceOk: Boolean;
  ScheduleOk: Boolean;
  PlugPlayOk: Boolean;
  PawnIOFailed: Boolean;
  Detail: String;
  Issues: String;
  MsgText: String;
  ErrCode: Integer;
begin
  Issues := '';
  PawnIOFailed := False;

  { 1. PawnIO Runtime Library }
  if IsWin64 then
    PawnIOLibOk := FileExists(ExpandConstant('{commonpf64}\PawnIO\PawnIOLib.dll')) or
                   FileExists(ExpandConstant('{commonpf}\PawnIO\PawnIOLib.dll'))
  else
    PawnIOLibOk := FileExists(ExpandConstant('{commonpf}\PawnIO\PawnIOLib.dll'));

  if PawnIOLibOk then
    Log('Prerequisite OK: PawnIOLib.dll found')
  else
  begin
    Log('Prerequisite FAILED: PawnIOLib.dll missing');
    Issues := Issues + '[X] PawnIO Runtime Library (Program Files\PawnIO\PawnIOLib.dll) - file not found' + #13#10;
    PawnIOFailed := True;
  end;

  { 2. PawnIO Kernel Driver (disable WOW64 FS redirection so System32 is not mapped to SysWOW64) }
  PawnIOSysOk := FileExists64(ExpandConstant('{win}\System32\drivers\PawnIO.sys'));
  if PawnIOSysOk then
    Log('Prerequisite OK: PawnIO.sys found')
  else
  begin
    Log('Prerequisite FAILED: PawnIO.sys missing');
    Issues := Issues + '[X] PawnIO Kernel Driver (Windows\System32\drivers\PawnIO.sys) - file not found' + #13#10;
    PawnIOFailed := True;
  end;

  { 3. PawnIO Driver Service (normally Demand Start = 3; any Start <> 4 is accepted) }
  PawnIOServiceOk := CheckServiceEnabled('PawnIO', Detail);
  if PawnIOServiceOk then
    Log('Prerequisite OK: Service PawnIO (' + Detail + ')')
  else
  begin
    Log('Prerequisite FAILED: Service PawnIO (' + Detail + ')');
    Issues := Issues + '[X] PawnIO Driver Service (PawnIO) - ' + Detail + #13#10;
    PawnIOFailed := True;
  end;

  { 4. Windows Task Scheduler Service (required for admin autostart task) }
  ScheduleOk := CheckServiceEnabled('Schedule', Detail);
  if ScheduleOk then
    Log('Prerequisite OK: Service Schedule (' + Detail + ')')
  else
  begin
    Log('Prerequisite FAILED: Service Schedule (' + Detail + ')');
    Issues := Issues + '[X] Windows Task Scheduler Service (Schedule) - ' + Detail + #13#10;
  end;

  { 5. Windows Plug and Play Service (required for HID/USB/SMBus devices) }
  PlugPlayOk := CheckServiceEnabled('PlugPlay', Detail);
  if PlugPlayOk then
    Log('Prerequisite OK: Service PlugPlay (' + Detail + ')')
  else
  begin
    Log('Prerequisite FAILED: Service PlugPlay (' + Detail + ')');
    Issues := Issues + '[X] Windows Plug and Play Service (PlugPlay) - ' + Detail + #13#10;
  end;

  if PawnIOLibOk and PawnIOSysOk and PawnIOServiceOk and ScheduleOk and PlugPlayOk then
  begin
    Result := True;
    Exit;
  end;

  if not WizardSilent then
  begin
    if PawnIOFailed then
    begin
      MsgText :=
        'RigCore cannot be installed until the following required prerequisites are installed and enabled:' + #13#10 + #13#10 +
        Issues + #13#10 +
        'Install or repair PawnIO, ensure the required Windows services are enabled, and run Setup again.' + #13#10 + #13#10 +
        'Would you like to open ' + PawnIODownloadUrl + ' now to download PawnIO?';
      if MsgBox(MsgText, mbCriticalError, MB_YESNO) = IDYES then
      begin
        if not ShellExec('open', PawnIODownloadUrl, '', '', SW_SHOWNORMAL, ewNoWait, ErrCode) then
          Log('Failed to open PawnIO URL (error ' + IntToStr(ErrCode) + ')');
      end;
    end
    else
    begin
      MsgText :=
        'RigCore cannot be installed because one or more required Windows services are missing or disabled:' + #13#10 + #13#10 +
        Issues + #13#10 +
        'Please enable the required service(s) above and run Setup again.';
      MsgBox(MsgText, mbCriticalError, MB_OK);
    end;
  end;

  Result := False;
end;

function UpdateReadyMemo(Space, NewLine, MemoUserInfoInfo, MemoDirInfo, MemoTypeInfo,
  MemoComponentsInfo, MemoGroupInfo, MemoTasksInfo: String): String;
begin
  Result := '';
  if MemoUserInfoInfo <> '' then
    Result := Result + MemoUserInfoInfo + NewLine + NewLine;
  if MemoDirInfo <> '' then
    Result := Result + MemoDirInfo + NewLine + NewLine;
  if MemoTypeInfo <> '' then
    Result := Result + MemoTypeInfo + NewLine + NewLine;
  if MemoComponentsInfo <> '' then
    Result := Result + MemoComponentsInfo + NewLine + NewLine;
  if MemoGroupInfo <> '' then
    Result := Result + MemoGroupInfo + NewLine + NewLine;
  if MemoTasksInfo <> '' then
    Result := Result + MemoTasksInfo + NewLine + NewLine;
  Result := Result + 'Prerequisites:' + NewLine +
    Space + 'PawnIO driver & runtime library: Verified' + NewLine +
    Space + 'Required Windows services (Schedule, PlugPlay): Verified';
end;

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
