; EduTools Windows-Assistent v2.0.0 — Inno Setup 6 Installer Script
; Baut installer\output\EduTools-Assistent-Setup.exe (Deutsch, 0 Terminal, ohne Admin-Pflicht)

#define MyAppName "EduTools Windows-Assistent"
#ifndef MyAppVersion
  #define MyAppVersion "2.0.0"
#endif
#define MyAppPublisher "EduTools"
#define MyAppURL "https://github.com/NisuSchnisuu/airplay_connector"
#define MyAppExeName "airplay-connector.exe"

[Setup]
AppId={{7E4B2F91-9A3C-4C1D-8E5F-2A6B1C8D3E4F}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
DefaultDirName={localappdata}\EduToolsAssistent
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=output
OutputBaseFilename=EduTools-Assistent-Setup
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=force
RestartApplications=no
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Languages]
Name: "german"; MessagesFile: "compiler:Languages\German.isl"

[Tasks]
Name: "beamerregie"; Description: "Beamer-Steuerung (Vollbild, Taskleisten-Schutz, Ton & Freeze)"; GroupDescription: "Aktivierte Module:"
Name: "airplay"; Description: "Kabellos verbinden / AirPlay (inkl. virtuellem 2. Bildschirm)"; GroupDescription: "Aktivierte Module:"
Name: "office"; Description: "PowerPoint & Dokumente (Referentenansicht & Word zu PDF)"; GroupDescription: "Aktivierte Module:"
Name: "autostart"; Description: "Automatisch im Hintergrund mit Windows starten (empfohlen)"; GroupDescription: "Startverhalten:"

[Files]
Source: "..\target\release\airplay-connector.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\drivers\parsec-vdd\parsec-vdd-0.45.0.0.exe"; DestDir: "{app}\drivers"; Flags: ignoreversion skipifsourcedoesntexist

[Icons]
Name: "{userprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; Comment: "EduTools Windows-Assistent (Beamer-Steuerung, AirPlay & Office)"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "EduToolsAssistent"; ValueData: """{app}\{#MyAppExeName}"" --tray"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
; Optional one-time Parsec VDD driver install (only interactive install, skipped on /VERYSILENT updates -> 0x UAC on updates!)
Filename: "{app}\drivers\parsec-vdd-0.45.0.0.exe"; Parameters: "/S"; Verb: "runas"; StatusMsg: "Installiere virtuellen 2. Bildschirm (Parsec VDD)..."; Flags: shellexec runhidden waituntilterminated skipifsilent skipifdoesntexist; Tasks: airplay; Check: NeedsParsecVddInstall
; Auto-launch silently in tray after BOTH interactive install AND /VERYSILENT self-update!
Filename: "{app}\{#MyAppExeName}"; Parameters: "--tray"; Description: "{#MyAppName} jetzt im Hintergrund starten"; Flags: nowait runhidden

[UninstallRun]
Filename: "powershell.exe"; Parameters: "-NoProfile -WindowStyle Hidden -Command ""try {{ Invoke-RestMethod -Method Post -Uri 'http://127.0.0.1:47823/shutdown' -TimeoutSec 2 }} catch {{}}"""; Flags: runhidden waituntilterminated; RunOnceId: "StopEduToolsAssistent"

[Code]
procedure ShutdownHelperPort(Port: Integer);
var
  Http: Variant;
begin
  try
    Http := CreateOleObject('WinHttp.WinHttpRequest.5.1');
    Http.SetTimeouts(500, 500, 1000, 1500);
    Http.Open('POST', 'http://127.0.0.1:' + IntToStr(Port) + '/shutdown', False);
    Http.Send('');
  except
    // Ignorieren, falls Dienst auf diesem Port nicht laeuft
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  // Beende eventuell laufende Instanzen aller 3 alten/neuen Helfer-Ports sauber
  ShutdownHelperPort(47823);
  ShutdownHelperPort(47822);
  ShutdownHelperPort(47821);
  Sleep(600);
  Result := '';
end;

function NeedsParsecVddInstall(): Boolean;
var
  ResultCode: Integer;
begin
  Result := True;
  if Exec('powershell.exe',
          '-NoProfile -NonInteractive -WindowStyle Hidden -Command "if (Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -match ''Parsec\\VDA'' -and $_.Status -eq ''OK'' }) { exit 0 } else { exit 1 }"',
          '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
  begin
    if ResultCode = 0 then
      Result := False;
  end;
end;

function BoolToJson(B: Boolean): String;
begin
  if B then Result := 'true' else Result := 'false';
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ConfigPath: String;
  Json: String;
begin
  if CurStep = ssPostInstall then
  begin
    ConfigPath := ExpandConstant('{localappdata}\EduToolsAssistent\config.json');
    if not FileExists(ConfigPath) then
    begin
      ForceDirectories(ExtractFileDir(ConfigPath));
      Json :=
        '{' + #13#10 +
        '  "rooms": [],' + #13#10 +
        '  "last_mode": "extend",' + #13#10 +
        '  "modules": {' + #13#10 +
        '    "beamerRegie": ' + BoolToJson(WizardIsTaskSelected('beamerregie')) + ',' + #13#10 +
        '    "airplay": ' + BoolToJson(WizardIsTaskSelected('airplay')) + ',' + #13#10 +
        '    "officeHelper": ' + BoolToJson(WizardIsTaskSelected('office')) + #13#10 +
        '  }' + #13#10 +
        '}' + #13#10;
      SaveStringToFile(ConfigPath, Json, False);
    end;
  end;
end;
