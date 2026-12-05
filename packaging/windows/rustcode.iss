; RustCode Inno Setup 6 script (Phase 12 M3).
;
; Built by scripts/package-installers.ps1, which passes:
;   /DAppVersion=<x.y.z> /DSourceDir=<bundle dir> /DOutputDir=<dist\installers> /DArch=<x64|arm64>
;   [/DIconFile=<rustcode.ico>]
; The bundle dir is the folder produced by scripts/package.ps1 (bin\, resources\, ext-host-js\).
;
; Install mode: per-user by default (no admin), per-machine when the user picks
; "Install for all users" (PrivilegesRequiredOverridesAllowed=dialog).

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #error SourceDir must be defined (/DSourceDir=...)
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif
#ifndef Arch
  #define Arch "x64"
#endif

#define AppName "RustCode"
#define AppExe "rustcode.exe"
#define AppId "{{7C3A1F52-8D4B-4E6A-9B1F-2C5D8E9A0B17}"

[Setup]
AppId={#AppId}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=RustCode Contributors
AppPublisherURL=https://github.com/revelino01/vscode-in-rust
AppSupportURL=https://github.com/revelino01/vscode-in-rust/issues
AppUpdatesURL=https://github.com/revelino01/vscode-in-rust/releases
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
OutputDir={#OutputDir}
OutputBaseFilename=RustCodeSetup-{#Arch}-{#AppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ChangesEnvironment=yes
ChangesAssociations=yes
UninstallDisplayIcon={app}\bin\{#AppExe}
#if Arch == "arm64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#endif
#ifdef IconFile
SetupIconFile={#IconFile}
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addcontextmenufiles"; Description: "Add ""Open with {#AppName}"" action to Windows Explorer file context menu"; GroupDescription: "Other:"; Flags: unchecked
Name: "addcontextmenufolders"; Description: "Add ""Open with {#AppName}"" action to Windows Explorer directory context menu"; GroupDescription: "Other:"; Flags: unchecked
Name: "associatewithfiles"; Description: "Register {#AppName} as an editor for supported file types"; GroupDescription: "Other:"
Name: "registerurlhandler"; Description: "Register rustcode:// URL protocol handler"; GroupDescription: "Other:"
Name: "addtopath"; Description: "Add to PATH (requires shell restart)"; GroupDescription: "Other:"

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
#ifdef IconFile
Source: "{#IconFile}"; DestDir: "{app}\resources\icons"; DestName: "rustcode.ico"; Flags: ignoreversion
#endif

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\bin\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\bin\{#AppExe}"; Tasks: desktopicon

[Registry]
; "Open with RustCode" for files, folders and folder backgrounds (HKCU or HKLM via HKA).
Root: HKA; Subkey: "Software\Classes\*\shell\RustCode"; ValueType: expandsz; ValueName: ""; ValueData: "Open w&ith {#AppName}"; Tasks: addcontextmenufiles; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\*\shell\RustCode"; ValueType: expandsz; ValueName: "Icon"; ValueData: "{app}\bin\{#AppExe}"; Tasks: addcontextmenufiles
Root: HKA; Subkey: "Software\Classes\*\shell\RustCode\command"; ValueType: expandsz; ValueName: ""; ValueData: """{app}\bin\{#AppExe}"" ""%1"""; Tasks: addcontextmenufiles
Root: HKA; Subkey: "Software\Classes\directory\shell\RustCode"; ValueType: expandsz; ValueName: ""; ValueData: "Open w&ith {#AppName}"; Tasks: addcontextmenufolders; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\directory\shell\RustCode"; ValueType: expandsz; ValueName: "Icon"; ValueData: "{app}\bin\{#AppExe}"; Tasks: addcontextmenufolders
Root: HKA; Subkey: "Software\Classes\directory\shell\RustCode\command"; ValueType: expandsz; ValueName: ""; ValueData: """{app}\bin\{#AppExe}"" ""%V"""; Tasks: addcontextmenufolders
Root: HKA; Subkey: "Software\Classes\directory\background\shell\RustCode"; ValueType: expandsz; ValueName: ""; ValueData: "Open w&ith {#AppName}"; Tasks: addcontextmenufolders; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\directory\background\shell\RustCode"; ValueType: expandsz; ValueName: "Icon"; ValueData: "{app}\bin\{#AppExe}"; Tasks: addcontextmenufolders
Root: HKA; Subkey: "Software\Classes\directory\background\shell\RustCode\command"; ValueType: expandsz; ValueName: ""; ValueData: """{app}\bin\{#AppExe}"" ""%V"""; Tasks: addcontextmenufolders
; ProgID used by the file associations below.
Root: HKA; Subkey: "Software\Classes\RustCode.SourceFile"; ValueType: string; ValueName: ""; ValueData: "{#AppName} Source File"; Tasks: associatewithfiles; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\RustCode.SourceFile\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\bin\{#AppExe},0"; Tasks: associatewithfiles
Root: HKA; Subkey: "Software\Classes\RustCode.SourceFile\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\bin\{#AppExe}"" ""%1"""; Tasks: associatewithfiles
Root: HKA; Subkey: "Software\Classes\.rs\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.toml\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.md\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.json\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.js\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.ts\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.py\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.go\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.c\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.cpp\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.h\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.yaml\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.yml\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
Root: HKA; Subkey: "Software\Classes\.txt\OpenWithProgids"; ValueType: none; ValueName: "RustCode.SourceFile"; Tasks: associatewithfiles; Flags: uninsdeletevalue
; OS URL protocol handlers (rustcode:// and rustcode-insiders://).
Root: HKA; Subkey: "Software\Classes\rustcode"; ValueType: string; ValueName: ""; ValueData: "URL:{#AppName} Protocol"; Tasks: registerurlhandler; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\rustcode"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Tasks: registerurlhandler
Root: HKA; Subkey: "Software\Classes\rustcode\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\bin\{#AppExe},0"; Tasks: registerurlhandler
Root: HKA; Subkey: "Software\Classes\rustcode\shell\open\command"; ValueType: expandsz; ValueName: ""; ValueData: """{app}\bin\{#AppExe}"" --open-url ""%1"""; Tasks: registerurlhandler
Root: HKA; Subkey: "Software\Classes\rustcode-insiders"; ValueType: string; ValueName: ""; ValueData: "URL:{#AppName} Insiders Protocol"; Tasks: registerurlhandler; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\rustcode-insiders"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Tasks: registerurlhandler
Root: HKA; Subkey: "Software\Classes\rustcode-insiders\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\bin\{#AppExe},0"; Tasks: registerurlhandler
Root: HKA; Subkey: "Software\Classes\rustcode-insiders\shell\open\command"; ValueType: expandsz; ValueName: ""; ValueData: """{app}\bin\{#AppExe}"" --open-url ""%1"""; Tasks: registerurlhandler

[Run]
Filename: "{app}\bin\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: filesandordirs; Name: "{app}\bin"
Type: filesandordirs; Name: "{app}\resources"
Type: filesandordirs; Name: "{app}\ext-host-js"

[Code]
const
  EnvironmentKeyUser = 'Environment';
  EnvironmentKeyMachine = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';

function PathRootKey(): Integer;
begin
  if IsAdminInstallMode() then
    Result := HKEY_LOCAL_MACHINE
  else
    Result := HKEY_CURRENT_USER;
end;

function PathSubKey(): String;
begin
  if IsAdminInstallMode() then
    Result := EnvironmentKeyMachine
  else
    Result := EnvironmentKeyUser;
end;

procedure AddToPath(Dir: String);
var
  Paths: String;
begin
  if not RegQueryStringValue(PathRootKey(), PathSubKey(), 'Path', Paths) then
    Paths := '';
  if Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Paths) + ';') > 0 then
    exit;
  if (Paths <> '') and (Copy(Paths, Length(Paths), 1) <> ';') then
    Paths := Paths + ';';
  Paths := Paths + Dir;
  RegWriteExpandStringValue(PathRootKey(), PathSubKey(), 'Path', Paths);
end;

procedure RemoveFromPath(Dir: String);
var
  Paths: String;
begin
  if not RegQueryStringValue(PathRootKey(), PathSubKey(), 'Path', Paths) then
    exit;
  Paths := ';' + Paths + ';';
  if StringChangeEx(Paths, ';' + Dir + ';', ';', True) = 0 then
    exit;
  Paths := Copy(Paths, 2, Length(Paths) - 2);
  RegWriteExpandStringValue(PathRootKey(), PathSubKey(), 'Path', Paths);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
    AddToPath(ExpandConstant('{app}\bin'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveFromPath(ExpandConstant('{app}\bin'));
end;
