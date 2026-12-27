#requires -Version 5.1
<#
.SYNOPSIS
    Descarga el paquete oficial de VB-CABLE y lo descomprime en winbuild\vbcable.

.DESCRIPTION
    El instalador de PurrfectMic incluye VB-CABLE (paquete oficial sin modificar) desde
    winbuild\vbcable. Este script lo prepara a partir de la web oficial de VB-Audio.

    VB-CABLE es donationware de VB-Audio (https://www.vb-cable.com). Se redistribuye el
    paquete oficial tal cual, sin modificar. El renombrado de endpoints lo hace
    rename-endpoints.ps1 en el registro de Windows, no el paquete de VB-CABLE.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File windows\vbcable\fetch-vbcable.ps1
#>
[CmdletBinding()]
param(
    [string]$Url = 'https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip',
    [string]$OutDir
)

$ErrorActionPreference = 'Stop'

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent (Split-Path -Parent $scriptDir)
if (-not $OutDir) {
    $OutDir = Join-Path $repoRoot 'winbuild\vbcable'
}

$zip = Join-Path ([System.IO.Path]::GetTempPath()) 'VBCABLE_Driver_Pack46.zip'
Write-Host "[fetch-vbcable] Descargando $Url"
Invoke-WebRequest -Uri $Url -OutFile $zip -UseBasicParsing
$hash = (Get-FileHash -Path $zip -Algorithm SHA256).Hash
Write-Host "[fetch-vbcable] SHA256: $hash"

if (Test-Path -LiteralPath $OutDir) {
    Remove-Item -LiteralPath $OutDir -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
Expand-Archive -Path $zip -DestinationPath $OutDir -Force

foreach ($required in @('VBCABLE_Setup_x64.exe', 'readme.txt')) {
    if (-not (Test-Path -LiteralPath (Join-Path $OutDir $required))) {
        throw "El paquete descargado no contiene $required. ¿Ha cambiado la URL de VB-CABLE?"
    }
}

Write-Host "[fetch-vbcable] Paquete listo en $OutDir"
Get-ChildItem -LiteralPath $OutDir -File | ForEach-Object { Write-Host ("  {0} ({1} bytes)" -f $_.Name, $_.Length) }
