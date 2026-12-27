#requires -Version 5.1
<#
.SYNOPSIS
    Instala VB-CABLE en silencio y conserva los dispositivos predeterminados de Windows.

.DESCRIPTION
    El programa de instalacion oficial de VB-CABLE (-i -h) pone "CABLE Input" como salida
    predeterminada. Este script guarda antes las salidas/entradas predeterminadas del
    usuario y, si tras instalar VB-CABLE el predeterminado ha pasado a ser el cable
    virtual, lo restaura al dispositivo que habia.

    Lo usa el instalador de PurrfectMic (Inno Setup) en modo silencioso. Tambien se puede
    ejecutar a mano como Administrador:
        powershell -File install-vbcable.ps1 -SetupDir C:\ruta\a\VBCABLE_Driver_Pack

    Codigos de salida: 0 correcto, 5 sin permisos de administrador, 6 no se encuentra
    VBCABLE_Setup_x64.exe, 1 error inesperado.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$SetupDir,
    [string]$SetupName = 'VBCABLE_Setup_x64.exe'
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

$setup = Join-Path $SetupDir $SetupName
if (-not (Test-Path -LiteralPath $setup)) {
    [Console]::Error.WriteLine("No se encontró el instalador de VB-CABLE en $setup")
    exit 6
}

if (-not ('PurrAudioDefaults' -as [type])) {
    Add-Type -Language CSharp -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class PurrAudioDefaults
{
    [StructLayout(LayoutKind.Sequential)]
    struct PROPERTYKEY { public Guid fmtid; public uint pid; }

    [StructLayout(LayoutKind.Sequential)]
    struct PROPVARIANT
    {
        public ushort vt; public ushort r1; public ushort r2; public ushort r3;
        public IntPtr p; public IntPtr q;
    }

    [ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")]
    class MMDeviceEnumeratorCom { }

    [ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDeviceEnumerator
    {
        [PreserveSig] int EnumAudioEndpoints(int dataFlow, int dwStateMask, out IntPtr ppDevices);
        [PreserveSig] int GetDefaultAudioEndpoint(int dataFlow, int role, out IMMDevice ppEndpoint);
        [PreserveSig] int GetDevice([MarshalAs(UnmanagedType.LPWStr)] string pwstrId, out IMMDevice ppDevice);
        [PreserveSig] int RegisterEndpointNotificationCallback(IntPtr pClient);
        [PreserveSig] int UnregisterEndpointNotificationCallback(IntPtr pClient);
    }

    [ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDevice
    {
        [PreserveSig] int Activate(ref Guid iid, uint dwClsCtx, IntPtr pActivationParams, out IntPtr ppInterface);
        [PreserveSig] int OpenPropertyStore(uint stgmAccess, out IPropertyStore ppProperties);
        [PreserveSig] int GetId([MarshalAs(UnmanagedType.LPWStr)] out string ppstrId);
        [PreserveSig] int GetState(out uint pdwState);
    }

    [ComImport, Guid("886d8eeb-8cf2-4446-8d02-cdba1dbdcf99"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IPropertyStore
    {
        [PreserveSig] int GetCount(out uint cProps);
        [PreserveSig] int GetAt(uint iProp, out PROPERTYKEY pkey);
        [PreserveSig] int GetValue(ref PROPERTYKEY key, out PROPVARIANT pv);
        [PreserveSig] int SetValue(ref PROPERTYKEY key, ref PROPVARIANT pv);
        [PreserveSig] int Commit();
    }

    [ComImport, Guid("870af99c-171d-4f9e-af0d-e63df40c2bc9")]
    class PolicyConfigClient { }

    [ComImport, Guid("f8679f50-850a-41cf-9c72-430f290290c8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IPolicyConfig
    {
        [PreserveSig] int GetMixFormat([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName, out IntPtr ppFormat);
        [PreserveSig] int GetDeviceFormat([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName, int bDefault, out IntPtr ppFormat);
        [PreserveSig] int ResetDeviceFormat([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName);
        [PreserveSig] int SetDeviceFormat([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName, IntPtr pEndpointFormat, IntPtr MixFormat);
        [PreserveSig] int GetProcessingPeriod([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName, int bDefault, out long pmftDefaultPeriod, out long pmftMinimumPeriod);
        [PreserveSig] int SetProcessingPeriod([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName, ref long pmftPeriod);
        [PreserveSig] int GetShareMode([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName, out IntPtr pMode);
        [PreserveSig] int SetShareMode([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName, IntPtr mode);
        [PreserveSig] int GetPropertyValue([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName, int bFxStore, IntPtr pKey, IntPtr pv);
        [PreserveSig] int SetPropertyValue([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName, int bFxStore, IntPtr pKey, IntPtr pv);
        [PreserveSig] int SetDefaultEndpoint([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName, int role);
        [PreserveSig] int SetEndpointVisibility([MarshalAs(UnmanagedType.LPWStr)] string pszDeviceName, int bVisible);
    }

    [DllImport("ole32.dll")]
    static extern int PropVariantClear(ref PROPVARIANT pvar);

    public static string GetDefaultId(int flow, int role)
    {
        try
        {
            var en = (IMMDeviceEnumerator)(new MMDeviceEnumeratorCom());
            IMMDevice dev;
            if (en.GetDefaultAudioEndpoint(flow, role, out dev) != 0 || dev == null) return null;
            string id; dev.GetId(out id);
            return id;
        }
        catch { return null; }
    }

    public static string GetFriendlyName(string id)
    {
        if (String.IsNullOrEmpty(id)) return "";
        try
        {
            var en = (IMMDeviceEnumerator)(new MMDeviceEnumeratorCom());
            IMMDevice dev;
            if (en.GetDevice(id, out dev) != 0 || dev == null) return "";
            IPropertyStore store;
            if (dev.OpenPropertyStore(0, out store) != 0 || store == null) return "";
            var key = new PROPERTYKEY { fmtid = new Guid("a45c254e-df1c-4efd-8020-67d146a850e0"), pid = 14 };
            PROPVARIANT pv;
            if (store.GetValue(ref key, out pv) == 0 && pv.vt == 31 && pv.p != IntPtr.Zero)
            {
                string name = Marshal.PtrToStringUni(pv.p);
                PropVariantClear(ref pv);
                return name;
            }
        }
        catch { }
        return "";
    }

    public static int SetDefault(string id, int role)
    {
        try
        {
            var pc = (IPolicyConfig)(new PolicyConfigClient());
            return pc.SetDefaultEndpoint(id, role);
        }
        catch { return -2147467259; }
    }
}
'@
}

function Test-IsVirtualCableName([string]$name) {
    if (-not $name) { return $false }
    return ($name -match 'VB-Audio Virtual Cable|CABLE Input|CABLE Output|PurrfectMic')
}

function Get-Defaults {
    $state = @{}
    foreach ($flow in 0, 1) {
        foreach ($role in 0, 1, 2) {
            $id = [PurrAudioDefaults]::GetDefaultId($flow, $role)
            $state["$flow-$role"] = [pscustomobject]@{
                Id   = $id
                Name = if ($id) { [PurrAudioDefaults]::GetFriendlyName($id) } else { '' }
            }
        }
    }
    return $state
}

$before = Get-Defaults
Write-Host 'Predeterminados antes de instalar VB-CABLE:'
foreach ($k in ($before.Keys | Sort-Object)) {
    Write-Host ("  {0}: {1}" -f $k, $before[$k].Name)
}

Write-Host "Ejecutando $setup -i -h ..."
$process = Start-Process -FilePath $setup -ArgumentList @('-i', '-h') -WorkingDirectory $SetupDir -Wait -PassThru
Write-Host ("Instalador de VB-CABLE terminado con codigo {0}." -f $process.ExitCode)
Start-Sleep -Milliseconds 1500

$after = Get-Defaults
foreach ($k in ($after.Keys | Sort-Object)) {
    $now = $after[$k]
    $old = $before[$k]
    if ((Test-IsVirtualCableName $now.Name) -and $old.Id -and ($old.Id -ne $now.Id) -and (-not (Test-IsVirtualCableName $old.Name))) {
        $flow = [int]($k.Split('-')[0])
        $role = [int]($k.Split('-')[1])
        $hr = [PurrAudioDefaults]::SetDefault($old.Id, $role)
        Write-Host ("  {0}: el predeterminado era el cable virtual; restaurado a '{1}' (HRESULT {2})." -f $k, $old.Name, $hr)
    }
}
exit 0
