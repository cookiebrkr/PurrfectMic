#requires -Version 5.1
<#
.SYNOPSIS
    Restaura los nombres originales de VB-CABLE ("CABLE Input" / "CABLE Output" y adaptador
    "VB-Audio Virtual Cable").

.DESCRIPTION
    Deshace el cambio hecho por rename-endpoints.ps1. Se ejecuta al desinstalar PurrfectMic
    para que VB-CABLE (que se deja instalado) vuelva a mostrar sus nombres originales.

    Codigos de salida: 0 correcto, 5 sin permisos de administrador, 1 error inesperado.
#>
[CmdletBinding()]
param(
    [string]$RenderName = 'PurrfectMic',
    [string]$CaptureName = 'PurrfectMic Mic',
    [string]$AdapterName = 'PurrfectMic Virtual Audio',
    [string]$VbCableMatch = 'VB-Audio Virtual Cable'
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

$DescValue = '{a45c254e-df1c-4efd-8020-67d146a850e0},2'   # PKEY_Device_DeviceDesc
$IfaceValue = '{b3f8fa53-0004-438e-9003-51a46e139bfc},6'  # PKEY_DeviceInterface_FriendlyName
$MmRoot = 'SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio'
$EnumRoot = 'SYSTEM\CurrentControlSet\Enum\ROOT\MEDIA'

function Restore-RegistryValue {
    param([string]$SubKeyPath, [string]$ValueName, [string]$NewValue)
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey(
        $SubKeyPath,
        [Microsoft.Win32.RegistryKeyPermissionCheck]::ReadWriteSubTree,
        [System.Security.AccessControl.RegistryRights]::SetValue)
    if ($null -eq $key) { throw "No se pudo abrir HKLM\$SubKeyPath." }
    try {
        $key.SetValue($ValueName, $NewValue, [Microsoft.Win32.RegistryValueKind]::String)
    } finally {
        $key.Close()
    }
}

function Restore-VbCableEndpoint {
    param(
        [string]$Flow,
        [string]$CurrentName,
        [string]$OriginalName
    )

    $hklm = [Microsoft.Win32.Registry]::LocalMachine
    $root = $hklm.OpenSubKey("$MmRoot\$Flow")
    if ($null -eq $root) { return 0 }

    $restored = 0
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
            if (-not $isVbCable) { continue }
            $keyPath = "$MmRoot\$Flow\$guid\Properties"

            if ($desc -eq $CurrentName) {
                Restore-RegistryValue -SubKeyPath $keyPath -ValueName $DescValue -NewValue $OriginalName
                Write-Host ("{0}: '{1}' -> '{2}'." -f $Flow, $CurrentName, $OriginalName)
                $restored++
            }
            if ($iface -eq $AdapterName) {
                Restore-RegistryValue -SubKeyPath $keyPath -ValueName $IfaceValue -NewValue $VbCableMatch
                Write-Host ("{0}: adaptador '{1}' -> '{2}'." -f $Flow, $AdapterName, $VbCableMatch)
                $restored++
            }
        }
    } finally {
        $root.Close()
    }
    return $restored
}

function Restore-DeviceFriendlyName {
    $restored = 0
    $hklm = [Microsoft.Win32.Registry]::LocalMachine
    $root = $hklm.OpenSubKey($EnumRoot)
    if ($null -eq $root) { return $restored }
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
            if (-not $isVbCable -or $current -ne $AdapterName) { continue }
            try {
                $key = $hklm.OpenSubKey($sub, [Microsoft.Win32.RegistryKeyPermissionCheck]::ReadWriteSubTree, [System.Security.AccessControl.RegistryRights]::SetValue)
                if ($null -ne $key) {
                    try { $key.DeleteValue('FriendlyName', $false) } finally { $key.Close() }
                }
                Write-Host ("Dispositivo {0}: nombre visible restaurado (sin FriendlyName)." -f $instance)
                $restored++
            } catch {
                Write-Host ("Aviso: no se pudo restaurar el dispositivo {0}: {1}" -f $instance, $_.Exception.Message)
            }
        }
    } finally {
        $root.Close()
    }
    return $restored
}

$count = 0
$count += Restore-VbCableEndpoint -Flow 'Render' -CurrentName $RenderName -OriginalName 'CABLE Input'
$count += Restore-VbCableEndpoint -Flow 'Capture' -CurrentName $CaptureName -OriginalName 'CABLE Output'
$count += Restore-DeviceFriendlyName

if ($count -eq 0) {
    Write-Host 'No habia nombres de VB-CABLE renombrados por PurrfectMic; nada que restaurar.'
} else {
    Write-Host ("Listo. Cambios restaurados: {0}." -f $count)
}
exit 0
