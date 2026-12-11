[Setup]
AppId={{62A913B5-CFE1-4D41-A8CB-3AC68469CDA9}
AppName=OwnCast
AppVersion={#AppRelease}
VersionInfoVersion={#AppRelease}.0
DefaultDirName={localappdata}\Programs\OwnCast
DefaultGroupName=OwnCast
UsePreviousGroup=no
UninstallDisplayIcon={app}\OwnCast.exe
SetupIconFile=assets\app_icon.ico
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19045
OutputDir=release
OutputBaseFilename=OwnCast-Setup-x64-{#AppRelease}
Compression=lzma2/max
LZMADictionarySize=131072
LZMANumBlockThreads=1
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
Source: "bundle\rust-licenses.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "target\release\owncast.exe"; DestDir: "{app}"; DestName: "OwnCast.exe"; Flags: ignoreversion
Source: "bundle\vcruntime140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "bundle\tools\yt-dlp.exe"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "bundle\tools\ffmpeg.exe"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "bundle\tools\ffprobe.exe"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "bundle\tools\deno.exe"; DestDir: "{app}\tools"; Flags: ignoreversion

[InstallDelete]
Type: files; Name: "{app}\youtube-audio.exe"
Type: files; Name: "{userprograms}\YouTube Audio\YouTube Audio.lnk"
Type: dirifempty; Name: "{userprograms}\YouTube Audio"

[Icons]
Name: "{group}\OwnCast"; Filename: "{app}\OwnCast.exe"

[Run]
Filename: "{app}\OwnCast.exe"; Description: "{cm:LaunchProgram,OwnCast}"; Flags: nowait postinstall skipifsilent
