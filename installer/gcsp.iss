[Setup]
AppName=工程算盘
AppVersion=0.1.0
AppPublisher=工程算盘自用版
DefaultDirName={autopf}\工程算盘
DefaultGroupName=工程算盘
OutputDir=..\dist
OutputBaseFilename=工程算盘_Setup_v0.1.0
Compression=lzma2
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
WizardStyle=modern
ChangesAssociations=yes

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "附加任务:"

[Files]
Source: "..\target\release\gcsp-app.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\*.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\target\release\*.pri"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\target\release\*.winmd"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\target\release\*.manifest"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\target\release\Microsoft.WindowsAppRuntime\*"; DestDir: "{app}\Microsoft.WindowsAppRuntime"; Flags: ignoreversion recursesubdirs createallsubdirs skipifsourcedoesntexist

[Icons]
Name: "{group}\工程算盘"; Filename: "{app}\gcsp-app.exe"
Name: "{autodesktop}\工程算盘"; Filename: "{app}\gcsp-app.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Classes\.gcsp"; ValueType: string; ValueName: ""; ValueData: "GcspProjectFile"; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\GcspProjectFile"; ValueType: string; ValueName: ""; ValueData: "工程算盘工程文件"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\GcspProjectFile\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\gcsp-app.exe"" ""%1"""

[Run]
Filename: "{app}\gcsp-app.exe"; Description: "立即运行 工程算盘"; Flags: nowait postinstall skipifsilent