; Inno Setup 6 script for Drawer. Build with packaging\build.ps1 (passes /DAppVersion=x.y.z).
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
AppId={{7C1E5B2A-4F3D-4A8B-9D61-2E0B7A93C5F4}
AppName=Drawer
AppVersion={#AppVersion}
AppVerName=Drawer {#AppVersion}
AppPublisher=Drawer contributors
AppPublisherURL=https://github.com/barchukmov/drawer
AppSupportURL=https://github.com/barchukmov/drawer
AppUpdatesURL=https://github.com/barchukmov/drawer
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Drawer
DisableProgramGroupPage=yes
DisableDirPage=auto
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern
SetupIconFile=..\assets\drawer.ico
UninstallDisplayIcon={app}\drawer.exe
LicenseFile=..\LICENSE
OutputDir=..\dist
OutputBaseFilename=Drawer-{#AppVersion}-setup
Compression=lzma2/max
SolidCompression=yes
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "startup"; Description: "Start Drawer when I sign in"; GroupDescription: "Startup:"
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked

[Files]
; Never ship or overwrite user data (drawer.ini, drawer-usage.ini, drawer.log).
Source: "..\target\release\drawer.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Drawer"; Filename: "{app}\drawer.exe"
Name: "{autodesktop}\Drawer"; Filename: "{app}\drawer.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "drawer"; ValueData: """{app}\drawer.exe"" --background"; Flags: uninsdeletevalue; Tasks: startup
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "drawer"; Flags: deletevalue; Tasks: not startup

[Run]
Filename: "{app}\drawer.exe"; Description: "Launch Drawer"; Flags: postinstall nowait skipifsilent

[UninstallDelete]
Type: filesandordirs; Name: "{app}\models"

[Code]
const
  URL_MODEL = 'https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/resolve/main/qwen2.5-1.5b-instruct-q4_k_m.gguf';
  MODEL_FILE = 'qwen2.5-1.5b-instruct-q4_k_m.gguf';
  IDX_EVERYTHING = 0;
  IDX_7ZIP = 1;
  IDX_TERMINAL = 2;
  IDX_LLAMA = 3;
  IDX_MODEL = 4;

var
  HelperPage: TInputOptionWizardPage;
  DownloadPage: TDownloadWizardPage;
  HelpersInitialized: Boolean;

function WingetPath: String;
begin
  Result := ExpandConstant('{localappdata}\Microsoft\WindowsApps\winget.exe');
end;

function HaveWinget: Boolean;
begin
  Result := FileExists(WingetPath);
end;

function InstalledEverything: Boolean;
begin
  Result := FileExists(ExpandConstant('{autopf}\Everything\Everything.exe'))
    or FileExists(ExpandConstant('{commonpf64}\Everything\Everything.exe'))
    or FileExists(ExpandConstant('{commonpf32}\Everything\Everything.exe'))
    or FileExists(ExpandConstant('{localappdata}\Programs\Everything\Everything.exe'));
end;

function InstalledEsCli: Boolean;
begin
  Result := FileExists(ExpandConstant('{commonpf64}\Everything\es.exe'))
    or FileExists(ExpandConstant('{localappdata}\Microsoft\WinGet\Links\es.exe'))
    or FileExists(ExpandConstant('{localappdata}\Microsoft\WinGet\Packages\voidtools.Everything.Cli_Microsoft.Winget.Source_8wekyb3d8bbwe\es.exe'));
end;

function Installed7Zip: Boolean;
begin
  Result := FileExists(ExpandConstant('{commonpf64}\7-Zip\7z.exe'))
    or FileExists(ExpandConstant('{commonpf32}\7-Zip\7z.exe'));
end;

function InstalledTerminal: Boolean;
begin
  Result := FileExists(ExpandConstant('{localappdata}\Microsoft\WindowsApps\wt.exe'));
end;

function InstalledLlama(const AppDir: String): Boolean;
begin
  Result := FileExists(ExpandConstant('{localappdata}\Microsoft\WinGet\Links\llama-server.exe'))
    or FileExists(AppDir + '\llama\llama-server.exe');
end;

function ModelPath(const AppDir: String): String;
begin
  Result := AppDir + '\models\' + MODEL_FILE;
end;

procedure SetItem(Index: Integer; const Title: String; Present, NeedsWinget: Boolean);
begin
  HelperPage.CheckListBox.ItemCaption[Index] := Title;
  if Present then
  begin
    HelperPage.CheckListBox.ItemCaption[Index] := Title + '  (already installed)';
    HelperPage.CheckListBox.Checked[Index] := False;
    HelperPage.CheckListBox.ItemEnabled[Index] := False;
  end
  else if NeedsWinget and not HaveWinget then
  begin
    HelperPage.CheckListBox.ItemCaption[Index] := Title + '  (needs winget / App Installer from the Microsoft Store)';
    HelperPage.CheckListBox.Checked[Index] := False;
    HelperPage.CheckListBox.ItemEnabled[Index] := False;
  end
  else
  begin
    HelperPage.CheckListBox.ItemEnabled[Index] := True;
    HelperPage.CheckListBox.Checked[Index] := (Index <> IDX_MODEL);
  end;
end;

procedure RefreshHelpers;
var
  AppDir: String;
begin
  AppDir := WizardDirValue;
  SetItem(IDX_EVERYTHING, 'Everything (voidtools) and its command-line tool - instant file search; used by Ctrl+Alt+F and the search bar', InstalledEverything and InstalledEsCli, True);
  SetItem(IDX_7ZIP, '7-Zip - used by the Ctrl+Alt+X extract / zip shortcut', Installed7Zip, True);
  SetItem(IDX_TERMINAL, 'Windows Terminal - used by the Ctrl+Alt+T "Open in Terminal" shortcut', InstalledTerminal, True);
  SetItem(IDX_LLAMA, 'llama.cpp - runs a local model for offline text cleanup', InstalledLlama(AppDir), True);
  SetItem(IDX_MODEL, 'Local cleanup model: Qwen2.5 1.5B Instruct (about 1.1 GB download, Apache-2.0)',
    FileExists(ModelPath(AppDir)) or FileExists(ExpandConstant('{localappdata}\FluidVoice\FluidIntelligence\Models\fluid-1.1-pico-q4_k_m.gguf')), False);
end;

procedure InitializeWizard;
begin
  HelperPage := CreateInputOptionPage(wpSelectTasks, 'Optional helpers',
    'Software Drawer can use',
    'Drawer works without these, but some features need them. Selected items are installed after Drawer itself. Anything that fails can be installed manually later.',
    False, False);
  HelperPage.Add('Everything');
  HelperPage.Add('7-Zip');
  HelperPage.Add('Windows Terminal');
  HelperPage.Add('llama.cpp');
  HelperPage.Add('Model');
  DownloadPage := CreateDownloadPage('Downloading helpers', 'Downloading the local cleanup model...', nil);
  HelpersInitialized := False;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = HelperPage.ID then
    RefreshHelpers;
end;

procedure QuitRunningDrawer(const AppDir: String);
var
  Code: Integer;
begin
  if FileExists(AppDir + '\drawer.exe') then
    Exec(AppDir + '\drawer.exe', '--quit', AppDir, SW_HIDE, ewWaitUntilTerminated, Code);
  Sleep(2000);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM drawer.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Sleep(300);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  QuitRunningDrawer(ExpandConstant('{app}'));
  Result := '';
end;

function InitializeUninstall: Boolean;
begin
  QuitRunningDrawer(ExpandConstant('{app}'));
  Result := True;
end;

function WingetInstall(const Id: String): Boolean;
var
  Code: Integer;
  Common: String;
begin
  Common := 'install --id ' + Id + ' --exact --silent --accept-package-agreements --accept-source-agreements';
  Result := Exec(WingetPath, Common + ' --scope user', '', SW_SHOWMINIMIZED, ewWaitUntilTerminated, Code) and (Code = 0);
  if not Result then
    Result := Exec(WingetPath, Common, '', SW_SHOWMINIMIZED, ewWaitUntilTerminated, Code) and (Code = 0);
end;

procedure TryWinget(Index: Integer; const Name, Id, Url: String; var Failed: String);
begin
  if not (HelperPage.CheckListBox.ItemEnabled[Index] and HelperPage.CheckListBox.Checked[Index]) then
    Exit;
  WizardForm.StatusLabel.Caption := 'Installing ' + Name + '...';
  WizardForm.FilenameLabel.Caption := 'winget install ' + Id;
  if not WingetInstall(Id) then
    Failed := Failed + #13#10 + '  - ' + Name + ': ' + Url;
end;

procedure InstallModel(var Failed: String);
var
  AppDir, Target: String;
begin
  if not (HelperPage.CheckListBox.ItemEnabled[IDX_MODEL] and HelperPage.CheckListBox.Checked[IDX_MODEL]) then
    Exit;
  AppDir := ExpandConstant('{app}');
  Target := ModelPath(AppDir);
  WizardForm.StatusLabel.Caption := 'Downloading the local cleanup model...';
  DownloadPage.Clear;
  DownloadPage.Add(URL_MODEL, MODEL_FILE, '');
  DownloadPage.Show;
  try
    try
      DownloadPage.Download;
      ForceDirectories(AppDir + '\models');
      if not FileCopy(ExpandConstant('{tmp}\' + MODEL_FILE), Target, False) then
        Failed := Failed + #13#10 + '  - Qwen2.5 1.5B model: copy to ' + Target + ' failed';
    except
      Failed := Failed + #13#10 + '  - Qwen2.5 1.5B model: ' + URL_MODEL + ' (save into ' + AppDir + '\models)';
    end;
  finally
    DownloadPage.Hide;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Failed: String;
begin
  if CurStep = ssPostInstall then
  begin
    Failed := '';
    // One checkbox, two packages: only the missing ones (installing an installed one fails).
    if not InstalledEverything then
      TryWinget(IDX_EVERYTHING, 'Everything', 'voidtools.Everything', 'https://www.voidtools.com/', Failed);
    if not InstalledEsCli then
      TryWinget(IDX_EVERYTHING, 'Everything command-line tool (es.exe)', 'voidtools.Everything.Cli', 'https://www.voidtools.com/downloads/', Failed);
    TryWinget(IDX_7ZIP, '7-Zip', '7zip.7zip', 'https://www.7-zip.org/', Failed);
    TryWinget(IDX_TERMINAL, 'Windows Terminal', 'Microsoft.WindowsTerminal', 'https://aka.ms/terminal', Failed);
    TryWinget(IDX_LLAMA, 'llama.cpp', 'ggml.llamacpp', 'https://github.com/ggml-org/llama.cpp/releases', Failed);
    InstallModel(Failed);
    if Failed <> '' then
      SuppressibleMsgBox('Drawer was installed, but these optional helpers could not be installed automatically:'
        + #13#10 + Failed + #13#10#13#10 + 'You can get them manually from the links above.',
        mbInformation, MB_OK, IDOK);
  end;
end;
