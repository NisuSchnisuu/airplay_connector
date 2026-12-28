param(
    [string]$SourceExe = "",
    [string]$DownloadUrl = "",
    [switch]$SkipVddPrompt
)

$ErrorActionPreference = 'Stop'

$InstallDir = Join-Path $env:LOCALAPPDATA 'EduToolsAirPlayConnector'
$TargetExe  = Join-Path $InstallDir 'airplay-connector.exe'
$HelperUrl  = 'http://127.0.0.1:47823'
$RunKeyPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$RunKeyName = 'EduToolsAirPlayConnector'

Write-Host "==========================================================" -ForegroundColor Cyan
Write-Host "  EduTools AirPlay Connector - Installation / Update" -ForegroundColor Cyan
Write-Host "==========================================================" -ForegroundColor Cyan
Write-Host ""

# 1. Stop any running instance cleanly via HTTP /shutdown
Write-Host "[1/6] Pruefe laufende Instanz auf $HelperUrl ..."
try {
    Invoke-RestMethod -Method Post -Uri "$HelperUrl/shutdown" -TimeoutSec 2 | Out-Null
    Write-Host "      Laufende Instanz wird sauber beendet..." -ForegroundColor Yellow
    Start-Sleep -Milliseconds 900
} catch {
    # Not running or already stopped
}

# Wait briefly if exe process is still winding down
for ($i = 0; $i -lt 10; $i++) {
    $proc = Get-Process -Name 'airplay-connector' -ErrorAction SilentlyContinue
    if (-not $proc) { break }
    Start-Sleep -Milliseconds 300
}
$stillRunning = Get-Process -Name 'airplay-connector' -ErrorAction SilentlyContinue
if ($stillRunning) {
    Write-Host "      Beende verbleibenden Prozess..." -ForegroundColor Yellow
    $stillRunning | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 400
}

# 2. Locate or download airplay-connector.exe
Write-Host "[2/6] Suche airplay-connector.exe ..."
$candidates = @()
if ($SourceExe) { $candidates += $SourceExe }
$candidates += (Join-Path $PSScriptRoot 'airplay-connector.exe')
$candidates += (Join-Path (Split-Path $PSScriptRoot -Parent) 'target\release\airplay-connector.exe')

$resolvedSource = $null
foreach ($c in $candidates) {
    if ($c -and (Test-Path -LiteralPath $c)) {
        $resolvedSource = (Resolve-Path -LiteralPath $c).Path
        break
    }
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

if ($resolvedSource) {
    Write-Host "      Kopiere von: $resolvedSource"
    Copy-Item -LiteralPath $resolvedSource -Destination $TargetExe -Force
} elseif ($DownloadUrl) {
    Write-Host "      Lade herunter von: $DownloadUrl"
    Invoke-WebRequest -Uri $DownloadUrl -OutFile $TargetExe -UseBasicParsing
} else {
    throw "airplay-connector.exe wurde weder neben dem Installer noch unter ..\target\release\ gefunden. Bitte -SourceExe oder -DownloadUrl angeben."
}
Write-Host "      Installiert nach: $TargetExe" -ForegroundColor Green

# 3. Configure HKCU Autostart (silent --tray, no admin rights required)
Write-Host "[3/6] Richte Windows-Benutzer-Autostart (--tray) ein ..."
if (-not (Test-Path $RunKeyPath)) {
    New-Item -Path $RunKeyPath -Force | Out-Null
}
Set-ItemProperty -Path $RunKeyPath -Name $RunKeyName -Value "`"$TargetExe`" --tray"
Write-Host "      Autostart gesetzt: $RunKeyName" -ForegroundColor Green

# 4. Create Start Menu shortcut for standalone 1-click UI
Write-Host "[4/6] Erstelle Startmenue-Verknuepfung ..."
$startMenuDir = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
$shortcutPath = Join-Path $startMenuDir 'EduTools AirPlay Connector.lnk'
$wsh = New-Object -ComObject WScript.Shell
$lnk = $wsh.CreateShortcut($shortcutPath)
$lnk.TargetPath = $TargetExe
$lnk.WorkingDirectory = $InstallDir
$lnk.IconLocation = "$TargetExe,0"
$lnk.Description = "EduTools AirPlay Connector (Kabellose Beamer-Verbindung)"
$lnk.Save()
Write-Host "      Verknuepfung erstellt: $shortcutPath" -ForegroundColor Green

# 5. Check Parsec Virtual Display Driver (optional one-time UAC setup)
Write-Host "[5/6] Pruefe virtuellen 2. Bildschirm-Treiber (Parsec VDD) ..."
$vddInstalled = $null -ne (Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -match 'Parsec\\VDA' -and $_.Status -eq 'OK' })
if ($vddInstalled) {
    Write-Host "      Parsec VDD ist bereits installiert und bereit." -ForegroundColor Green
} else {
    Write-Host "      Parsec VDD (Root\Parsec\VDA) ist noch nicht installiert." -ForegroundColor Yellow
    Write-Host "      Hinweis: Fuer den Modus 'Erweitern (Beamer-Buehne)' wird einmalig der signierte Parsec-VDD-Treiber benoetigt (erfordert UAC/Admin)."
    $vddCandidates = @(
        (Join-Path $PSScriptRoot 'parsec-vdd-0.45.0.0.exe'),
        (Join-Path (Split-Path $PSScriptRoot -Parent) 'drivers\parsec-vdd\parsec-vdd-0.45.0.0.exe')
    )
    $vddInstaller = $vddCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if ($vddInstaller -and (-not $SkipVddPrompt)) {
        $ans = Read-Host "      Parsec VDD jetzt einmalig installieren? [J/N]"
        if ($ans -match '^[JjYy]') {
            Write-Host "      Starte Treiber-Installer (UAC-Bestaetigung erforderlich)..."
            $p = Start-Process -FilePath $vddInstaller -ArgumentList '/S' -Verb RunAs -Wait -PassThru
            if ($p.ExitCode -eq 0) {
                Write-Host "      Parsec VDD erfolgreich installiert." -ForegroundColor Green
            } else {
                Write-Host "      Parsec VDD Installer beendet mit Code $($p.ExitCode)." -ForegroundColor Yellow
            }
        }
    } elseif (-not $vddInstaller) {
        Write-Host "      (Kein lokaler parsec-vdd-0.45.0.0.exe gefunden; Modus 'Duplizieren' funktioniert auch ohne Treiber.)" -ForegroundColor Yellow
    }
}

# 6. Start invisibly in tray and verify /health
Write-Host "[6/6] Starte EduTools AirPlay Connector unsichtbar im Hintergrund ..."
Start-Process -FilePath $TargetExe -ArgumentList '--tray' -WorkingDirectory $InstallDir

$healthy = $false
for ($i = 0; $i -lt 15; $i++) {
    Start-Sleep -Milliseconds 300
    try {
        $h = Invoke-RestMethod -Uri "$HelperUrl/health" -TimeoutSec 2
        if ($h.ok) {
            Write-Host "      Aktiv! Version: v$($h.version) | Status: $($h.state) | Virtueller Monitor: $($h.virtualDisplaySupported)" -ForegroundColor Green
            $healthy = $true
            break
        }
    } catch {}
}

if (-not $healthy) {
    throw "Server antwortet nach dem Start nicht auf $HelperUrl/health."
}

Write-Host ""
Write-Host "Fertig! EduTools AirPlay Connector laeuft jetzt unsichtbar im System-Tray." -ForegroundColor Cyan
Write-Host "Du kannst jetzt direkt in EduTools auf das AirPlay-Symbol klicken." -ForegroundColor Cyan
