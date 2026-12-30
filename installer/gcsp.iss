#ifndef AppVer
  #define AppVer "1.3.0-beta.10"
#endif

[Setup]
AppName=松鼠算量
AppVersion={#AppVer}
AppPublisher=松鼠算量
DefaultDirName={autopf}\松鼠算量
DefaultGroupName=松鼠算量
OutputDir=..\dist
OutputBaseFilename=songshu-qto-win-x64-v{#AppVer}-setup
MinVersion=10.0.17763
Compression=lzma2
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
WizardStyle=modern
ChangesAssociations=yes
#ifdef HasIcon
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\gcsp-app.exe
#endif

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "附加任务:"

[Files]
Source: "..\stage\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\松鼠算量"; Filename: "{app}\gcsp-app.exe"
Name: "{autodesktop}\松鼠算量"; Filename: "{app}\gcsp-app.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Classes\.gcsp"; ValueType: string; ValueName: ""; ValueData: "SquirrelQtyFile"; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\SquirrelQtyFile"; ValueType: string; ValueName: ""; ValueData: "松鼠算量工程文件"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\SquirrelQtyFile\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\gcsp-app.exe"" ""%1"""

[Run]
Filename: "{app}\gcsp-app.exe"; Description: "立即运行 松鼠算量"; Flags: nowait postinstall skipifsilent