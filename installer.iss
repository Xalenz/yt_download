[Setup]
AppId={{62A913B5-CFE1-4D41-A8CB-3AC68469CDA9}
AppName=YouTube Audio
AppVersion={#AppRelease}
VersionInfoVersion={#AppRelease}.0
DefaultDirName={localappdata}\Programs\YouTube Audio
DefaultGroupName=YouTube Audio
UninstallDisplayIcon={app}\youtube-audio.exe
SetupIconFile=..\app_icon.ico
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19045
OutputDir=release
OutputBaseFilename=YouTube-Audio-Setup-x64-{#AppRelease}
Compression=lzma2/max
LZMADictionarySize=131072
LZMANumBlockThreads=1
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
Source: "licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "target\release\youtube-download.exe"; DestDir: "{app}"; DestName: "youtube-audio.exe"; Flags: ignoreversion
Source: "bundle\vcruntime140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "bundle\tools\yt-dlp.exe"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "bundle\tools\ffmpeg.exe"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "bundle\tools\ffprobe.exe"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "bundle\tools\deno.exe"; DestDir: "{app}\tools"; Flags: ignoreversion

[Icons]
Name: "{group}\YouTube Audio"; Filename: "{app}\youtube-audio.exe"

[Run]
Filename: "{app}\youtube-audio.exe"; Description: "{cm:LaunchProgram,YouTube Audio}"; Flags: nowait postinstall skipifsilent
