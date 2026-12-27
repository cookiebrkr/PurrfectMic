#requires -Version 5.1
<#
.SYNOPSIS
    Restaura los nombres originales de los endpoints de VB-CABLE ("CABLE Input" y
    "CABLE Output").

.DESCRIPTION
    Deshace el cambio hecho por rename-endpoints.ps1. Se ejecuta al desinstalar PurrfectMic
    para que VB-CABLE (que se deja instalado) vuelva a mostrar sus nombres originales.

    Codigos de salida: 0 correcto, 5 sin permisos de administrador, 1 error inesperado.
#>
[CmdletBinding()]
param(
    [string]$RenderName = 'PurrfectMic',
    [string]$CaptureName = 'PurrfectMic Mic',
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
            if ($iface -notlike "*$VbCableMatch*" -or $desc -ne $CurrentName) { continue }

            $key = $hklm.OpenSubKey(
                "$MmRoot\$Flow\$guid\Properties",
                [Microsoft.Win32.RegistryKeyPermissionCheck]::ReadWriteSubTree,
                [System.Security.AccessControl.RegistryRights]::SetValue)
            if ($null -eq $key) { throw "No se pudo abrir HKLM\$MmRoot\$Flow\$guid\Properties." }
            try {
                $key.SetValue($DescValue, $OriginalName, [Microsoft.Win32.RegistryValueKind]::String)
            } finally {
                $key.Close()
            }
            Write-Host ("{0}: '{1}' -> '{2}'." -f $Flow, $CurrentName, $OriginalName)
            $restored++
        }
    } finally {
        $root.Close()
    }
    return $restored
}

$count = 0
$count += Restore-VbCableEndpoint -Flow 'Render' -CurrentName $RenderName -OriginalName 'CABLE Input'
$count += Restore-VbCableEndpoint -Flow 'Capture' -CurrentName $CaptureName -OriginalName 'CABLE Output'

if ($count -eq 0) {
    Write-Host 'No habia endpoints de VB-CABLE renombrados por PurrfectMic; nada que restaurar.'
} else {
    Write-Host ("Listo. Endpoints restaurados: {0}." -f $count)
}
exit 0
