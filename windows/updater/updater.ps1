#requires -Version 5.1
<#
.SYNOPSIS
    Actualizador de PurrfectMic (lo usa la app; tambien se puede ejecutar a mano).

.DESCRIPTION
    Modos:
      Check   Consulta el origen de actualizaciones y devuelve un JSON por stdout con:
                { "status": "available", "latest": "0.5.0", "url": "...", "sha256": "...", "notes": "..." }
              o { "status": "latest", ... } o { "status": "error", "message": "..." }.

              Formatos de origen admitidos:
                a) GitHub Releases API (https://api.github.com/repos/<owner>/<repo>/releases/latest):
                   usa tag_name como version y el asset cuyo nombre termine en Setup...exe
                   (si el asset trae "digest": "sha256:..." se usa para verificar).
                b) Manifiesto JSON simple:
                   { "version": "0.5.0", "url": "https://.../PurrfectMicSetup.exe", "sha256": "...", "notes": "..." }

      Install Descarga el instalador a %LOCALAPPDATA%\PurrfectMic\updates, verifica el
              SHA-256 si se indica, escribe ready.txt (o error.txt si falla), espera a
              que termine el proceso -WaitPid (la app), ejecuta el instalador en silencio
              y vuelve a abrir PurrfectMic.

    La app lanza este script con -NoProfile -NonInteractive -ExecutionPolicy Bypass.
#>
param(
    [ValidateSet('Check', 'Install')]
    [string]$Mode = 'Check',
    [string]$Url = '',
    [string]$Current = '0.0.0',
    [string]$DownloadUrl = '',
    [string]$Version = '',
    [string]$Sha256 = '',
    [int]$WaitPid = 0,
    [string]$StateDir = ''
)

$ErrorActionPreference = 'Stop'
# La barra de progreso de Invoke-WebRequest en Windows PowerShell 5.1 vuelve lentisima
# la descarga de instaladores grandes (y mas aun sin ventana); se desactiva.
$ProgressPreference = 'SilentlyContinue'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }
try { [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 } catch { }

function Normalize-Version([string]$v) {
    if (-not $v) { return '0.0.0' }
    $n = ($v.Trim() -replace '^[vV]', '')
    $n = ($n -split '[-+]')[0]
    return $n
}

function Send-Result([hashtable]$obj) {
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress -Depth 5))
}

function Get-UpdateDir {
    if ($StateDir) { return $StateDir }
    return (Join-Path $env:LOCALAPPDATA 'PurrfectMic\updates')
}

if ($Mode -eq 'Check') {
    try {
        if (-not $Url) { throw 'Falta la URL del origen de actualizaciones' }
        $headers = @{
            'User-Agent' = 'PurrfectMic-Updater'
            'Accept'     = 'application/vnd.github+json, application/json'
        }
        $feed = Invoke-RestMethod -Uri $Url -Headers $headers -TimeoutSec 20 -UseBasicParsing
        if ($feed -is [string]) { $feed = $feed | ConvertFrom-Json }

        $latest = $null
        $download = $null
        $sha = ''
        $notes = ''
        if ($feed.version) {
            # Manifiesto simple
            $latest = [string]$feed.version
            if ($feed.url) { $download = [string]$feed.url }
            if ($feed.sha256) { $sha = [string]$feed.sha256 }
            if ($feed.notes) { $notes = [string]$feed.notes }
        } elseif ($feed.tag_name) {
            # GitHub Releases
            $latest = [string]$feed.tag_name
            if ($feed.body) { $notes = [string]$feed.body }
            $asset = @($feed.assets) | Where-Object { $_.name -match '(?i)Setup.*\.exe$' } | Select-Object -First 1
            if ($asset) {
                $download = [string]$asset.browser_download_url
                if ($asset.digest -and ($asset.digest -match '(?i)^sha256:(.+)$')) { $sha = $Matches[1] }
            }
        }

        if (-not $latest) {
            Send-Result @{ status = 'error'; message = 'El origen de actualizaciones no indica ninguna version' }
            exit 0
        }

        $curV = [version](Normalize-Version $Current)
        $newV = [version](Normalize-Version $latest)
        if ($newV -gt $curV) {
            if (-not $download) {
                Send-Result @{ status = 'error'; message = 'Hay una version nueva pero el origen no incluye el instalador' }
            } else {
                Send-Result @{
                    status  = 'available'
                    current = $curV.ToString()
                    latest  = $newV.ToString()
                    url     = $download
                    sha256  = $sha
                    notes   = $notes
                }
            }
        } else {
            Send-Result @{ status = 'latest'; current = $curV.ToString(); latest = $newV.ToString() }
        }
    } catch {
        Send-Result @{ status = 'error'; message = $_.Exception.Message }
    }
    exit 0
}

# ---------------------------------------------------------------- Install
$dir = Get-UpdateDir
$readyFile = Join-Path $dir 'ready.txt'
$errorFile = Join-Path $dir 'error.txt'
try {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    Remove-Item -LiteralPath $readyFile, $errorFile -Force -ErrorAction SilentlyContinue
    if (-not $DownloadUrl) { throw 'No se indico la URL de descarga del instalador' }
    $safeVer = if ($Version) { Normalize-Version $Version } else { 'new' }
    $installer = Join-Path $dir ("PurrfectMicSetup-" + $safeVer + ".exe")

    $wc = New-Object System.Net.WebClient
    $wc.Headers.Add('User-Agent', 'PurrfectMic-Updater')
    try {
        $wc.DownloadFile($DownloadUrl, $installer)
    } finally {
        $wc.Dispose()
    }

    if ($Sha256) {
        # SHA-256 con .NET directamente (Get-FileHash falla si PSModulePath viene de
        # PowerShell 7, p.ej. cuando la app se abre desde una terminal de pwsh).
        $sha = [System.Security.Cryptography.SHA256]::Create()
        $stream = [System.IO.File]::OpenRead($installer)
        try {
            $hash = ([BitConverter]::ToString($sha.ComputeHash($stream)) -replace '-', '').ToLowerInvariant()
        } finally {
            $stream.Dispose()
            $sha.Dispose()
        }
        if ($hash -ne $Sha256.ToLowerInvariant()) {
            Remove-Item -LiteralPath $installer -Force -ErrorAction SilentlyContinue
            throw 'La comprobacion SHA-256 del instalador descargado ha fallado'
        }
    }

    Set-Content -LiteralPath $readyFile -Value $safeVer -Encoding ASCII

    if ($WaitPid -gt 0) {
        try { Wait-Process -Id $WaitPid -Timeout 40 -ErrorAction SilentlyContinue } catch { }
    }

    $proc = Start-Process -FilePath $installer -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CLOSEAPPLICATIONS' -PassThru -Wait
    if ($proc.ExitCode -ne 0) {
        throw ("El instalador termino con codigo " + $proc.ExitCode)
    }

    $exe = $null
    try {
        $key = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{C7D4E2B1-9A3F-4E6C-B8D5-1F2A7C9E4D63}_is1' -ErrorAction Stop
        if ($key.InstallLocation) { $exe = Join-Path $key.InstallLocation 'PurrfectMic.exe' }
    } catch { }
    if ((-not $exe) -or (-not (Test-Path -LiteralPath $exe))) { $exe = 'C:\Program Files\PurrfectMic\PurrfectMic.exe' }
    if (Test-Path -LiteralPath $exe) {
        Start-Process -FilePath $exe -WorkingDirectory (Split-Path -Parent $exe)
    }
    # Limpieza: el instalador descargado y ready.txt ya no hacen falta.
    Start-Sleep -Milliseconds 300
    Remove-Item -LiteralPath $readyFile, $installer -Force -ErrorAction SilentlyContinue
} catch {
    $msg = $_.Exception.Message
    try { Set-Content -LiteralPath $errorFile -Value $msg -Encoding UTF8 } catch { }
}
exit 0
