<#
.SYNOPSIS
    Installs the programs in this release folder for the current user.

.DESCRIPTION
    Copies every .exe next to this script to %LOCALAPPDATA%\Programs\<name>,
    removes the "downloaded from the internet" mark from each copy, and adds
    that folder to the user PATH. Needs no admin rights.

    <name> is the base name of the .exe when there is one, such as dirzilla.
    With several, pass -Name.

    Nothing in this script is specific to one tool, so the same file can ship
    in the release of any of them.

    Open a new terminal afterwards: a script cannot change the PATH of the
    terminal that started it.

.PARAMETER Uninstall
    Removes the .exe files this release ships from the install folder. The
    folder and its PATH entry go too, once the folder is empty.

.PARAMETER Name
    The install folder name, under %LOCALAPPDATA%\Programs. Needed only when
    the release has more than one .exe.

.EXAMPLE
    .\install.ps1 -WhatIf
    Shows what would be copied and whether PATH would change. Writes nothing.

.EXAMPLE
    .\install.ps1 -Uninstall
#>
[CmdletBinding(SupportsShouldProcess)]
param(
    [switch]$Uninstall,
    [string]$Name = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-ReleaseExes {
    <# The .exe files next to this script: what this release ships. #>
    $found = @(Get-ChildItem -LiteralPath $PSScriptRoot -Filter '*.exe' -File)
    if ($found.Count -eq 0) {
        throw ("No .exe next to $PSCommandPath. Run this script from the unzipped " +
               "release folder, not from the source repo.")
    }
    return $found
}

function Get-InstallDir {
    param([Parameter(Mandatory)][System.IO.FileInfo[]]$Exes)

    $folder = $Name
    if (-not $folder) {
        if ($Exes.Count -gt 1) {
            $list = ($Exes | ForEach-Object { $_.Name }) -join ', '
            throw "This release has more than one program ($list). Pass -Name <folder>."
        }
        $folder = $Exes[0].BaseName
    }
    if ($folder -match '[\\/:*?"<>|]' -or $folder -in @('.', '..')) {
        throw "-Name '$folder' is not a plain folder name."
    }
    if (-not $env:LOCALAPPDATA) { throw 'LOCALAPPDATA is not set, so there is nowhere to install to.' }

    return Join-Path (Join-Path $env:LOCALAPPDATA 'Programs') $folder
}

function Get-NormalPath {
    <# A PATH entry in a form that compares equal however it was typed. #>
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Entry)
    return [Environment]::ExpandEnvironmentVariables($Entry.Trim().Trim('"')).TrimEnd('\')
}

# The registry, not [Environment]::GetEnvironmentVariable: that returns PATH with
# %VAR% entries already expanded, and writing it back would replace every
# %VAR% entry with today's value for good.
function Read-UserPath {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment')
    try {
        if ($null -eq $key -or $null -eq $key.GetValue('Path')) {
            return [pscustomobject]@{ Value = ''; Kind = [Microsoft.Win32.RegistryValueKind]::ExpandString }
        }
        return [pscustomobject]@{
            Value = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            Kind  = $key.GetValueKind('Path')
        }
    }
    finally { if ($key) { $key.Dispose() } }
}

function Write-UserPath {
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string]$Value,
        [Parameter(Mandatory)][Microsoft.Win32.RegistryValueKind]$Kind
    )

    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    try { $key.SetValue('Path', $Value, $Kind) }
    finally { $key.Dispose() }

    Send-EnvironmentChange
}

function Send-EnvironmentChange {
    <#
        Tells Explorer the environment changed, so terminals started from now
        on see the new PATH without a sign-out.
    #>
    if (-not ('InstallScript.Native' -as [type])) {
        Add-Type -Namespace InstallScript -Name Native -MemberDefinition @'
[DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint Msg, UIntPtr wParam,
    string lParam, uint fuFlags, uint uTimeout, out UIntPtr lpdwResult);
'@
    }
    $HWND_BROADCAST = [IntPtr]0xffff
    $WM_SETTINGCHANGE = 0x1A
    $SMTO_ABORTIFHUNG = 0x2
    $result = [UIntPtr]::Zero
    # A failed broadcast is not fatal: the PATH is saved, and a sign-out picks it up.
    [void][InstallScript.Native]::SendMessageTimeout($HWND_BROADCAST, $WM_SETTINGCHANGE,
        [UIntPtr]::Zero, 'Environment', $SMTO_ABORTIFHUNG, 5000, [ref]$result)
}

function Test-PathHas {
    param([Parameter(Mandatory)][AllowEmptyString()][string]$PathValue,
          [Parameter(Mandatory)][string]$Dir)
    $want = Get-NormalPath $Dir
    foreach ($entry in $PathValue -split ';') {
        if ($entry.Trim() -and (Get-NormalPath $entry) -eq $want) { return $true }
    }
    return $false
}

function Add-ToUserPath {
    param([Parameter(Mandatory)][string]$Dir)

    $current = Read-UserPath
    if (Test-PathHas -PathValue $current.Value -Dir $Dir) {
        Write-Host "  PATH already has $Dir"
        return $false
    }
    if (-not $PSCmdlet.ShouldProcess('user PATH', "Add $Dir")) { return $false }

    $new = if ($current.Value.Trim()) { $current.Value.TrimEnd(';') + ";$Dir" } else { $Dir }
    Write-UserPath -Value $new -Kind $current.Kind
    Write-Host "  added $Dir to the user PATH"
    return $true
}

function Remove-FromUserPath {
    param([Parameter(Mandatory)][string]$Dir)

    $current = Read-UserPath
    if (-not (Test-PathHas -PathValue $current.Value -Dir $Dir)) { return }
    if (-not $PSCmdlet.ShouldProcess('user PATH', "Remove $Dir")) { return }

    $want = Get-NormalPath $Dir
    $kept = @($current.Value -split ';' | Where-Object { $_.Trim() -and (Get-NormalPath $_) -ne $want })
    Write-UserPath -Value ($kept -join ';') -Kind $current.Kind
    Write-Host "  removed $Dir from the user PATH"
}

function Test-FileInUse {
    <# True if Windows will not let the file be replaced or deleted right now. #>
    param([Parameter(Mandatory)][string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) { return $false }
    try {
        $stream = [System.IO.File]::Open($Path, 'Open', 'ReadWrite', 'None')
        $stream.Dispose()
        return $false
    }
    catch {
        # Only a sharing violation means "in use". Anything else, such as an
        # antivirus block, is reported as it is rather than as "running".
        $inner = $_.Exception.InnerException
        if ($inner -is [System.IO.IOException] -and ($inner.HResult -band 0xFFFF) -eq 32) { return $true }
        throw "Cannot open ${Path}: $(if ($inner) { $inner.Message } else { $_.Exception.Message })"
    }
}

function Assert-NotRunning {
    param([Parameter(Mandatory)][string]$Dir, [Parameter(Mandatory)][System.IO.FileInfo[]]$Exes)
    $busy = @($Exes | Where-Object { Test-FileInUse (Join-Path $Dir $_.Name) } | ForEach-Object { $_.Name })
    if ($busy.Count -gt 0) {
        throw "$($busy -join ', ') is running. Quit it and try again."
    }
}

function Install-Release {
    param([Parameter(Mandatory)][string]$Dir, [Parameter(Mandatory)][System.IO.FileInfo[]]$Exes)

    Write-Host "Installing to $Dir"
    Assert-NotRunning -Dir $Dir -Exes $Exes

    if (-not (Test-Path -LiteralPath $Dir) -and $PSCmdlet.ShouldProcess($Dir, 'Create folder')) {
        New-Item -ItemType Directory -Path $Dir -Force | Out-Null
    }

    foreach ($exe in $Exes) {
        $dest = Join-Path $Dir $exe.Name
        if ($PSCmdlet.ShouldProcess($dest, "Copy $($exe.Name)")) {
            Copy-Item -LiteralPath $exe.FullName -Destination $dest -Force
            # The copy keeps the download mark, which makes SmartScreen stop it on first run.
            Unblock-File -LiteralPath $dest
            Write-Host "  copied $($exe.Name)"
        }
    }

    $added = Add-ToUserPath -Dir $Dir

    Write-Host ''
    if ($WhatIfPreference) {
        Write-Host 'Dry run: nothing was changed.'
        return
    }
    $first = $Exes[0].BaseName
    if ($added) {
        Write-Host "Done. Open a new terminal, then run: $first --version"
    }
    else {
        Write-Host "Done. Run: $first --version"
    }
}

function Uninstall-Release {
    param([Parameter(Mandatory)][string]$Dir, [Parameter(Mandatory)][System.IO.FileInfo[]]$Exes)

    Write-Host "Uninstalling from $Dir"
    if (Test-Path -LiteralPath $Dir) {
        Assert-NotRunning -Dir $Dir -Exes $Exes

        foreach ($exe in $Exes) {
            $dest = Join-Path $Dir $exe.Name
            if ((Test-Path -LiteralPath $dest) -and $PSCmdlet.ShouldProcess($dest, 'Delete')) {
                Remove-Item -LiteralPath $dest -Force
                Write-Host "  deleted $($exe.Name)"
            }
        }

        # Only files this release ships were deleted. Anything else in the
        # folder was put there by something else, so the folder stays.
        $left = @(Get-ChildItem -LiteralPath $Dir -Force |
                  Where-Object { $Exes.Name -notcontains $_.Name })
        if ($left.Count -gt 0) {
            Write-Host "  $Dir still holds $($left.Count) other item(s), so it and its PATH entry stay"
            return
        }
        if ($PSCmdlet.ShouldProcess($Dir, 'Delete empty folder')) {
            Remove-Item -LiteralPath $Dir -Force
            Write-Host "  deleted $Dir"
        }
    }
    else {
        Write-Host "  $Dir does not exist"
    }

    Remove-FromUserPath -Dir $Dir
    Write-Host ''
    Write-Host $(if ($WhatIfPreference) { 'Dry run: nothing was changed.' } else { 'Done.' })
}

try {
    $exes = Get-ReleaseExes
    $dir  = Get-InstallDir -Exes $exes

    if ($Uninstall) { Uninstall-Release -Dir $dir -Exes $exes }
    else            { Install-Release   -Dir $dir -Exes $exes }
}
catch {
    # One readable line for the person installing, not a PowerShell stack trace.
    Write-Host ''
    Write-Host "Error: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
