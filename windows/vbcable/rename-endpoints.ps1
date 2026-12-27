#requires -Version 5.1
<#
.SYNOPSIS
    Renombra los endpoints y el adaptador de VB-CABLE a PurrfectMic / PurrfectMic Mic.

.DESCRIPTION
    VB-CABLE (VB-Audio Virtual Cable, firmado por Microsoft) expone:
      - Render  "CABLE Input"  -> la app envia aqui la voz procesada
      - Capture "CABLE Output" -> las demas apps graban desde aqui

    Este script cambia el nombre visible de esos dos endpoints y el nombre del adaptador
    en el registro de Windows (MMDevices):
      - PKEY_Device_DeviceDesc            "CABLE Input" / "CABLE Output"
            -> "PurrfectMic" / "PurrfectMic Mic"
      - PKEY_DeviceInterface_FriendlyName "VB-Audio Virtual Cable"
            -> "PurrfectMic Virtual Audio"
      - FriendlyName del dispositivo raiz VB-CABLE (Administrador de dispositivos)
            -> "PurrfectMic Virtual Audio"

    En Sonido / WASAPI quedan como:
      "PurrfectMic (PurrfectMic Virtual Audio)"
      "PurrfectMic Mic (PurrfectMic Virtual Audio)"

    Es un cambio cosmetico y no oficial: no toca los binarios de VB-CABLE ni necesita
    firma de driver ni testsigning. Si se reinstala/actualiza VB-CABLE puede ser necesario
    volver a ejecutarlo. Debe ejecutarse como Administrador.

    Codigos de salida: 0 correcto (renombrado o ya estaba), 2 no se encontraron los
    endpoints de VB-CABLE, 5 sin permisos de administrador, 1 error inesperado.
#>
[CmdletBinding()]
param(
    [string]$RenderName = 'PurrfectMic',
    [string]$CaptureName = 'PurrfectMic Mic',
    [string]$AdapterName = 'PurrfectMic Virtual Audio',
    [string]$VbCableMatch = 'VB-Audio Virtual Cable',
    [int]$WaitSeconds = 45
)

$ErrorActionPreference = 'Stop'

function Test-IsAdmin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

if (-not (Test-IsAdmin)) {
    [Console]::Error.WriteLine('Este script necesita permisos de administrador (ejecútalo como Administrador).')
    exit 5
}

# Propiedades de los endpoints de audio (HKLM\...\MMDevices\Audio\<flujo>\<guid>\Properties)
$DescValue = '{a45c254e-df1c-4efd-8020-67d146a850e0},2'   # PKEY_Device_DeviceDesc (nombre visible)
$IfaceValue = '{b3f8fa53-0004-438e-9003-51a46e139bfc},6'  # PKEY_DeviceInterface_FriendlyName (adaptador)
$MmRoot = 'SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio'
$EnumRoot = 'SYSTEM\CurrentControlSet\Enum\ROOT\MEDIA'

function Find-VbCableEndpoint {
    param(
        [string]$Flow,
        [string[]]$CandidateDescriptions,
        [string]$TargetName
    )

    $hklm = [Microsoft.Win32.Registry]::LocalMachine
    $root = $hklm.OpenSubKey("$MmRoot\$Flow")
    if ($null -eq $root) { return @() }

    $found = @()
    try {
        foreach ($guid in $root.GetSubKeyNames()) {
            $props = $root.OpenSubKey("$guid\Properties")
            if ($null -eq $props) { continue }
            try {
                $iface = [string]$props.GetValue($IfaceValue, '')
                $desc = [string]$props.GetValue($DescValue, '')
            } finally {
                $props.Close()
            }
            $isVbCable = ($iface -like "*$VbCableMatch*") -or ($iface -eq $AdapterName)
            if ($isVbCable -and ($CandidateDescriptions -contains $desc)) {
                $found += [pscustomobject]@{
                    Flow     = $Flow
                    Key      = "$MmRoot\$Flow\$guid\Properties"
                    OldName  = $desc
                    NewName  = $TargetName
                    OldIface = $iface
                    NewIface = $AdapterName
                }
            }
        }
    } finally {
        $root.Close()
    }
    return $found
}

function Set-RegistryString {
    param([string]$SubKeyPath, [string]$ValueName, [string]$NewValue)

    # La clave Properties es propiedad de SYSTEM; Administradores solo tiene el derecho
    # SetValue. Hay que abrirla pidiendo exactamente ese derecho (Set-ItemProperty pide
    # tambien CreateSubKey y devuelve "Acceso denegado").
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey(
        $SubKeyPath,
        [Microsoft.Win32.RegistryKeyPermissionCheck]::ReadWriteSubTree,
        [System.Security.AccessControl.RegistryRights]::SetValue)
    if ($null -eq $key) {
        throw "No se pudo abrir HKLM\$SubKeyPath con permiso de escritura."
    }
    try {
        $key.SetValue($ValueName, $NewValue, [Microsoft.Win32.RegistryValueKind]::String)
    } finally {
        $key.Close()
    }
}

function Set-DeviceFriendlyName {
    param([string]$NewName)

    $changed = 0
    $hklm = [Microsoft.Win32.Registry]::LocalMachine
    $root = $hklm.OpenSubKey($EnumRoot)
    if ($null -eq $root) { return $changed }
    try {
        foreach ($instance in $root.GetSubKeyNames()) {
            $sub = "$EnumRoot\$instance"
            $dev = $hklm.OpenSubKey($sub)
            if ($null -eq $dev) { continue }
            try {
                $hwids = @($dev.GetValue('HardwareID', @()))
                $desc = [string]$dev.GetValue('DeviceDesc', '')
                $current = [string]$dev.GetValue('FriendlyName', '')
            } finally {
                $dev.Close()
            }
            $isVbCable = (($hwids -join ' ') -match 'VBAudio') -or ($desc -like "*$VbCableMatch*")
            if (-not $isVbCable) { continue }
            if ($current -eq $NewName) { continue }
            try {
                Set-RegistryString -SubKeyPath $sub -ValueName 'FriendlyName' -NewValue $NewName
                Write-Host ("Dispositivo {0}: nombre visible -> '{1}'." -f $instance, $NewName)
                $changed++
            } catch {
                Write-Host ("Aviso: no se pudo renombrar el dispositivo {0}: {1}" -f $instance, $_.Exception.Message)
            }
        }
    } finally {
        $root.Close()
    }
    return $changed
}

# Esperar a que VB-CABLE exponga sus endpoints (recien instalado puede tardar unos segundos).
$deadline = (Get-Date).AddSeconds([Math]::Max(0, $WaitSeconds))
do {
    $render = @(Find-VbCableEndpoint -Flow 'Render' -CandidateDescriptions @('CABLE Input', $RenderName) -TargetName $RenderName)
    $capture = @(Find-VbCableEndpoint -Flow 'Capture' -CandidateDescriptions @('CABLE Output', $CaptureName) -TargetName $CaptureName)
    if ($render.Count -gt 0 -and $capture.Count -gt 0) { break }
    if ((Get-Date) -ge $deadline) { break }
    Start-Sleep -Milliseconds 1500
} while ($true)

if ($render.Count -eq 0 -or $capture.Count -eq 0) {
    [Console]::Error.WriteLine('No se encontraron los endpoints de VB-CABLE ("CABLE Input" y "CABLE Output"). Instala VB-CABLE, reinicia si hace falta y vuelve a ejecutar este script.')
    exit 2
}

$changed = 0
foreach ($endpoint in @($render + $capture)) {
    if ($endpoint.OldName -eq $endpoint.NewName) {
        Write-Host ("{0}: ya se llama '{1}'." -f $endpoint.Flow, $endpoint.NewName)
    } else {
        Set-RegistryString -SubKeyPath $endpoint.Key -ValueName $DescValue -NewValue $endpoint.NewName
        Write-Host ("{0}: '{1}' -> '{2}'." -f $endpoint.Flow, $endpoint.OldName, $endpoint.NewName)
        $changed++
    }
    if ($endpoint.OldIface -ne $endpoint.NewIface) {
        Set-RegistryString -SubKeyPath $endpoint.Key -ValueName $IfaceValue -NewValue $endpoint.NewIface
        Write-Host ("{0}: adaptador '{1}' -> '{2}'." -f $endpoint.Flow, $endpoint.OldIface, $endpoint.NewIface)
        $changed++
    }
}

$devChanged = Set-DeviceFriendlyName -NewName $AdapterName
$changed += $devChanged

Write-Host ("Listo. Cambios aplicados ahora: {0}. Nombres visibles: '{1}' y '{2}' (adaptador '{3}')." -f $changed, $RenderName, $CaptureName, $AdapterName)
exit 0
