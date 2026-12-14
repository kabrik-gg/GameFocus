#ifndef MyAppVersion
  #define MyAppVersion "1.0.0"
#endif

#define MyAppName "GameFocus"
#define MyAppPublisher "GameFocus"
#define MyAppExeName "GameFocus.exe"

[Setup]
AppId={{7D5F2B8E-9C41-4A6D-B3E2-8F14C6A92E01}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..
OutputBaseFilename=GameFocus_Setup_{#MyAppVersion}
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern dynamic
ShowLanguageDialog=auto
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductName={#MyAppName}
VersionInfoDescription=Установщик GameFocus

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
russian.TaskDesktopIcon=Создать значок на Рабочем столе
english.TaskDesktopIcon=Create a desktop shortcut
russian.TaskAutoStart=Запускать вместе с Windows (свёрнутым в трей)
english.TaskAutoStart=Start with Windows (minimized to tray)
russian.RemoveUserDataPrompt=Удалить настройки, правила и статистику GameFocus из профиля пользователя?
english.RemoveUserDataPrompt=Remove GameFocus settings, rules, and statistics from your user profile?
russian.MaintTitle=Обнаружена установленная версия GameFocus
english.MaintTitle=Existing GameFocus installation detected
russian.MaintSubtitle=Выберите действие: обновить или удалить программу.
english.MaintSubtitle=Choose whether to update or uninstall the application.
russian.MaintSubCaption=GameFocus уже установлен на этом компьютере. Выберите нужное действие и нажмите «Далее»:
english.MaintSubCaption=GameFocus is already installed on this computer. Select an action and click Next:
russian.MaintReinstall=Обновить или переустановить GameFocus
english.MaintReinstall=Update or reinstall GameFocus
russian.MaintUninstall=Удалить GameFocus с компьютера
english.MaintUninstall=Uninstall GameFocus from this computer
russian.ConfirmUninstallPrompt=Вы действительно хотите удалить GameFocus с компьютера?
english.ConfirmUninstallPrompt=Are you sure you want to uninstall GameFocus from this computer?
russian.UninstallCompletedMsg=GameFocus успешно удалён с компьютера.
english.UninstallCompletedMsg=GameFocus has been uninstalled from this computer.

[Tasks]
Name: "desktopicon"; Description: "{cm:TaskDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "autostart"; Description: "{cm:TaskAutoStart}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "..\target\release\GameFocus.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\WebView2Loader.dll"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "SOFTWARE\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "GameFocus"; Flags: deletevalue uninsdeletevalue

[Run]
Filename: "{app}\{#MyAppExeName}"; Parameters: "--enable-autostart"; Flags: runhidden waituntilterminated; Tasks: autostart
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent runascurrentuser

[UninstallRun]
Filename: "{sys}\schtasks.exe"; Parameters: "/Delete /TN ""GameFocus"" /F"; Flags: runhidden; RunOnceId: "DeleteGameFocusTask"

[Code]
const
  INNO_UNINSTALL_KEY = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{7D5F2B8E-9C41-4A6D-B3E2-8F14C6A92E01}_is1';
  LEGACY_UNINSTALL_KEY = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\GameFocus';

var
  MaintPage: TInputOptionWizardPage;
  HasExistingInstall: Boolean;
  UninstallCompleted: Boolean;

function GetInnoInstallDir(): string;
var
  Dir: string;
begin
  Result := '';
  if RegQueryStringValue(HKLM, INNO_UNINSTALL_KEY, 'InstallLocation', Dir) or
     RegQueryStringValue(HKLM32, INNO_UNINSTALL_KEY, 'InstallLocation', Dir) then
    Result := RemoveBackslashUnlessRoot(Trim(Dir));
end;

function GetInnoUninstallExe(): string;
var
  UninstStr: string;
begin
  Result := '';
  if RegQueryStringValue(HKLM, INNO_UNINSTALL_KEY, 'UninstallString', UninstStr) or
     RegQueryStringValue(HKLM32, INNO_UNINSTALL_KEY, 'UninstallString', UninstStr) then
  begin
    UninstStr := RemoveQuotes(Trim(UninstStr));
    if FileExists(UninstStr) then
      Result := UninstStr;
  end;
end;

function HasLegacyInstall(): Boolean;
begin
  Result :=
    FileExists(ExpandConstant('{localappdata}\Programs\GameFocus\GameFocus.exe')) or
    RegKeyExists(HKCU, LEGACY_UNINSTALL_KEY);
end;

function IsGameFocusInstalled(): Boolean;
begin
  Result := (GetInnoUninstallExe() <> '') or HasLegacyInstall();
end;

procedure StopRunningGameFocus(ExplicitAppExe: string);
var
  ResultCode: Integer;
  InnoDir, InnoExe, LocalExe: string;
  Signaled: Boolean;
begin
  Signaled := False;
  if (ExplicitAppExe <> '') and FileExists(ExplicitAppExe) then
  begin
    Exec(ExplicitAppExe, '--exit', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Signaled := True;
  end;

  InnoDir := GetInnoInstallDir();
  if InnoDir <> '' then
  begin
    InnoExe := AddBackslash(InnoDir) + 'GameFocus.exe';
    if (CompareText(ExplicitAppExe, InnoExe) <> 0) and FileExists(InnoExe) then
    begin
      Exec(InnoExe, '--exit', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
      Signaled := True;
    end;
  end;

  LocalExe := ExpandConstant('{localappdata}\Programs\GameFocus\GameFocus.exe');
  if (CompareText(ExplicitAppExe, LocalExe) <> 0) and FileExists(LocalExe) then
  begin
    Exec(LocalExe, '--exit', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Signaled := True;
  end;

  if Signaled then
    Sleep(2500);

  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM GameFocus.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(300);
end;

procedure CleanupLegacyInstall();
var
  LocalDir, LnkPath: string;
begin
  LocalDir := ExpandConstant('{localappdata}\Programs\GameFocus');
  if DirExists(LocalDir) then
    DelTree(LocalDir, True, True, True);

  LnkPath := ExpandConstant('{userprograms}\GameFocus.lnk');
  if FileExists(LnkPath) then
    DeleteFile(LnkPath);

  if RegKeyExists(HKCU, LEGACY_UNINSTALL_KEY) then
    RegDeleteKeyIncludingSubkeys(HKCU, LEGACY_UNINSTALL_KEY);

  RegDeleteValue(HKCU, 'SOFTWARE\Microsoft\Windows\CurrentVersion\Run', 'GameFocus');
end;

procedure PerformFullUninstall();
var
  UninstExe, DataDir: string;
  ResultCode: Integer;
begin
  StopRunningGameFocus('');

  UninstExe := GetInnoUninstallExe();
  if UninstExe <> '' then
    Exec(UninstExe, '/VERYSILENT /NORESTART', '', SW_SHOW, ewWaitUntilTerminated, ResultCode);

  CleanupLegacyInstall();

  Exec(ExpandConstant('{sys}\schtasks.exe'), '/Delete /TN "GameFocus" /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);

  DataDir := ExpandConstant('{userappdata}\GameFocus');
  if DirExists(DataDir) then
  begin
    if MsgBox(CustomMessage('RemoveUserDataPrompt'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      DelTree(DataDir, True, True, True);
  end;
end;

procedure InitializeWizard();
begin
  UninstallCompleted := False;
  HasExistingInstall := IsGameFocusInstalled();
  if HasExistingInstall then
  begin
    MaintPage := CreateInputOptionPage(
      wpWelcome,
      CustomMessage('MaintTitle'),
      CustomMessage('MaintSubtitle'),
      CustomMessage('MaintSubCaption'),
      True,
      False
    );
    MaintPage.Add(CustomMessage('MaintReinstall'));
    MaintPage.Add(CustomMessage('MaintUninstall'));
    MaintPage.SelectedValueIndex := 0;
  end;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if HasExistingInstall and (CurPageID = MaintPage.ID) and (MaintPage.SelectedValueIndex = 1) then
  begin
    if MsgBox(CustomMessage('ConfirmUninstallPrompt'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) <> IDYES then
    begin
      Result := False;
      Exit;
    end;
    PerformFullUninstall();
    MsgBox(CustomMessage('UninstallCompletedMsg'), mbInformation, MB_OK);
    UninstallCompleted := True;
    WizardForm.Close;
    Result := False;
  end;
end;

procedure CancelButtonClick(CurPageID: Integer; var Cancel, Confirm: Boolean);
begin
  if UninstallCompleted then
  begin
    Cancel := True;
    Confirm := False;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopRunningGameFocus(ExpandConstant('{app}\GameFocus.exe'));
  CleanupLegacyInstall();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  StopRunningGameFocus(ExpandConstant('{app}\GameFocus.exe'));
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: string;
begin
  if (CurUninstallStep = usPostUninstall) and (not UninstallSilent) then
  begin
    DataDir := ExpandConstant('{userappdata}\GameFocus');
    if DirExists(DataDir) then
    begin
      if MsgBox(CustomMessage('RemoveUserDataPrompt'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
        DelTree(DataDir, True, True, True);
    end;
  end;
end;
