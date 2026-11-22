; Inno Setup 6 script of the EasyMail installer (specification §19).
; Built by scripts\build-installer.ps1, which passes:
;   /DAppVersion=...  /DNumericVersion=a.b.c.d  /DSourceDir=<PyInstaller output>  /DOutputDir=...
;   /DSigned and /Seasymailsign=... when a signing certificate is configured.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #error SourceDir (PyInstaller output folder) is required
#endif
#ifndef NumericVersion
  #define NumericVersion "0.0.0.0"
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif
#ifdef Signed
  #define VersionLabel AppVersion
#else
  #define VersionLabel AppVersion + " (nepodepsaný předběžný build)"
#endif

[Setup]
; Never change AppId: later versions install over this one by it.
AppId={{F9D85CE2-4C50-4E39-8DB5-327224B8CF6E}
AppName=EasyMail
AppVersion={#AppVersion}
AppVerName=EasyMail {#VersionLabel}
AppPublisher=Martin Baláž
AppCopyright=© 2026 Martin Baláž
AppPublisherURL=https://github.com/balaz-martin/easymail
AppSupportURL=https://github.com/balaz-martin/easymail/issues
AppUpdatesURL=https://github.com/balaz-martin/easymail/releases
; GNU GPL 3 or later: shown before installation and installed with the program.
LicenseFile=..\..\LICENSE
VersionInfoVersion={#NumericVersion}
VersionInfoProductName=EasyMail
; Per-user installation by default (no administrator rights needed); the
; installer offers an installation for all users, which needs them.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
DefaultDirName={autopf}\EasyMail
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 11
MinVersion=10.0.22000
OutputDir={#OutputDir}
OutputBaseFilename=EasyMail-{#AppVersion}-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
UninstallDisplayName=EasyMail
UninstallDisplayIcon={app}\EasyMail.exe
; Running EasyMail is closed (Restart Manager) before files are replaced.
CloseApplications=yes
RestartApplications=no
SetupLogging=yes
#ifdef Signed
SignTool=easymailsign
SignedUninstaller=yes
#endif

[Languages]
Name: "czech"; MessagesFile: "compiler:Languages\Czech.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\EasyMail"; Filename: "{app}\EasyMail.exe"; Comment: "Přístupný e-mailový klient"
Name: "{autodesktop}\EasyMail"; Filename: "{app}\EasyMail.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\EasyMail.exe"; Description: "{cm:LaunchProgram,EasyMail}"; Flags: nowait postinstall skipifsilent

[Code]
var
  DeleteLocalData: Boolean;

{ Uninstallation asks whether the local data is kept (§19). Default: keep.
  Silent uninstallation keeps it unless /DELETEDATA=1 is given. }
function InitializeUninstall(): Boolean;
begin
  if UninstallSilent then
    DeleteLocalData := ExpandConstant('{param:DELETEDATA|0}') = '1'
  else
    DeleteLocalData := MsgBox(
      'Chcete odstranit také místní data EasyMail?' + #13#10#13#10 +
      'Smaže se šifrovaná databáze se staženou poštou, koncepty a frontou k odeslání, ' +
      'zálohy, protokoly a hesla účtů uložená ve Správci přihlašovacích údajů Windows. ' +
      'Pošta na serverech zůstane zachována.' + #13#10#13#10 +
      'Zvolte Ne, pokud chcete data zachovat, například pro novou instalaci.',
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
  { Deleting is irreversible: a second, explicit confirmation (default No). }
  if DeleteLocalData and not UninstallSilent then
    DeleteLocalData := MsgBox(
      'Opravdu nevratně smazat místní data EasyMail?' + #13#10#13#10 +
      'Po nové instalaci bude nutné znovu přidat účty, zadat hesla a stáhnout všechny zprávy ze serveru. ' +
      'Neodeslané zprávy ve frontě K odeslání a koncepty, které nejsou na serveru, budou ztraceny.',
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
begin
  { Before the program files are removed: the program itself removes its
    data and its secrets in the credential store. }
  if (CurUninstallStep = usUninstall) and DeleteLocalData then
  begin
    if not Exec(ExpandConstant('{app}\EasyMail.exe'), '--remove-local-data', '', SW_HIDE,
                ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
    begin
      Log('EasyMail --remove-local-data failed, code ' + IntToStr(ResultCode));
      if not UninstallSilent then
        MsgBox('Místní data se nepodařilo odstranit úplně. Zbývající soubory najdete ve složce ' +
               ExpandConstant('{localappdata}') + '\EasyMail a hesla ve Správci přihlašovacích údajů ' +
               'Windows pod názvem EasyMail.', mbError, MB_OK);
    end;
  end;
end;
