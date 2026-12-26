[CmdletBinding()]
param(
    [ValidateNotNullOrEmpty()]
    [string]$Version
)

$ErrorActionPreference = 'Stop'
$versionPattern = '(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)'
$repository = 'plp-lang/termnav'
$asset = 'termnav-x86_64-pc-windows-msvc.exe'

$architecture = $env:PROCESSOR_ARCHITEW6432
if (-not $architecture) {
    $architecture = $env:PROCESSOR_ARCHITECTURE
}
if ($architecture -ne 'AMD64' -or -not $env:LOCALAPPDATA) {
    throw 'This installer requires Windows x64.'
}

$installDirectory = Join-Path $env:LOCALAPPDATA 'Termnav'
$binDirectory = Join-Path $installDirectory 'bin'
$binary = Join-Path $binDirectory 'termnav.exe'

function Test-CurrentVersion([string]$InstalledVersion, [string]$ReleaseVersion) {
    $installedParts = $InstalledVersion.Split('.')
    $releaseParts = $ReleaseVersion.Split('.')
    for ($index = 0; $index -lt 3; $index++) {
        $left = [decimal]$installedParts[$index]
        $right = [decimal]$releaseParts[$index]
        if ($left -ne $right) {
            return $left -gt $right
        }
    }
    return $true
}

function Add-TermnavPath([string]$Directory) {
    $environmentKey = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    try {
        $userPath = $environmentKey.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        $kind = if ($environmentKey.GetValueNames() -contains 'Path') {
            $environmentKey.GetValueKind('Path')
        } else {
            [Microsoft.Win32.RegistryValueKind]::ExpandString
        }
        $expanded = if ($kind -eq 'ExpandString') { [Environment]::ExpandEnvironmentVariables($userPath) } else { $userPath }
        if (($expanded -split ';') -notcontains $Directory) {
            if (-not ('Termnav.EnvironmentNotification' -as [type])) {
                Add-Type -Namespace Termnav -Name EnvironmentNotification -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern IntPtr SendMessageTimeout(IntPtr window, uint message,
    UIntPtr wParam, string lParam, uint flags, uint timeout, out UIntPtr result);
'@
            }
            $newPath = if ($userPath) { "$Directory;$userPath" } else { $Directory }
            $environmentKey.SetValue('Path', $newPath, $kind)
            $result = [UIntPtr]::Zero
            # Notify Explorer and other applications of the user environment change.
            [Termnav.EnvironmentNotification]::SendMessageTimeout(
                [IntPtr]0xFFFF, 0x001A, [UIntPtr]::Zero, 'Environment', 2, 1000, [ref]$result
            ) | Out-Null
        }
    } finally {
        $environmentKey.Dispose()
    }
    if (($env:Path -split ';') -notcontains $Directory) {
        $env:Path = if ($env:Path) { "$Directory;$env:Path" } else { $Directory }
    }
}

function Get-TermnavVersion([string]$Executable) {
    try {
        $reported = & $Executable --version 2>$null
        if ($LASTEXITCODE -eq 0 -and $reported -is [string] -and $reported -cmatch "\Atermnav (?<version>$versionPattern)\z") {
            return $Matches.version
        }
    } catch {
        Write-Verbose "Could not read the version from $Executable."
    }
}

function Install-Termnav {
    if ($Version) {
        $selected = $Version.TrimStart('v')
    } else {
        $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$repository/releases/latest"
        if ($release.tag_name -cnotmatch "\Av(?<version>$versionPattern)\z") {
            throw 'No stable release was found.'
        }
        $selected = $Matches.version
    }

    $installed = if (Test-Path -LiteralPath $binary -PathType Leaf) {
        Get-TermnavVersion $binary
    }
    if (-not $Version) {
        if ($installed -and (Test-CurrentVersion $installed $selected)) {
            $selected = $installed
        }
        $other = Get-Command -Name 'termnav.exe' -CommandType Application -ErrorAction SilentlyContinue |
            Select-Object -First 1
        if ($other -and $other.Source -ne $binary) {
            $otherVersion = Get-TermnavVersion $other.Source
            if ($otherVersion -and $otherVersion -ne $selected -and (Test-CurrentVersion $otherVersion $selected)) {
                Write-Host "Keeping newer Termnav $otherVersion on PATH."
                return
            }
        }
    }

    if ($installed -eq $selected) {
        Write-Host "Termnav $installed is already installed."
        Add-TermnavPath $binDirectory
        return
    }

    $staging = Join-Path $binDirectory ".termnav-$([guid]::NewGuid())"
    [IO.Directory]::CreateDirectory($staging) | Out-Null

    try {
        $url = "https://github.com/$repository/releases/download/v$selected/$asset"
        $checksum = Join-Path $staging 'checksum'
        $download = Join-Path $staging 'termnav.exe'
        Invoke-WebRequest -UseBasicParsing -Uri "$url.sha256" -OutFile $checksum
        Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $download

        $expected = (Get-Content -LiteralPath $checksum -Raw).Trim()
        $actual = (Get-FileHash -LiteralPath $download -Algorithm SHA256).Hash
        if ($expected -notmatch '\A[0-9a-f]{64}\z' -or $expected -ne $actual) {
            throw 'SHA-256 checksum mismatch.'
        }
        $reported = & $download --version
        if ($LASTEXITCODE -ne 0 -or $reported -isnot [string] -or $reported -cne "termnav $selected") {
            throw 'The downloaded executable could not report the expected version.'
        }

        if ([IO.File]::Exists($binary)) {
            try {
                [IO.File]::Replace($download, $binary, [NullString]::Value)
            } catch {
                throw "Could not replace $binary. Close any running Termnav processes and retry. $_"
            }
        } else {
            [IO.File]::Move($download, $binary)
        }
        Write-Host "Installed Termnav $selected in $binDirectory."
    } finally {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
    Add-TermnavPath $binDirectory
}

if ($Version -and $Version -cnotmatch "\Av?$versionPattern\z") {
    throw 'Version must be X.Y.Z or vX.Y.Z.'
}

[IO.Directory]::CreateDirectory($binDirectory) | Out-Null
try {
    $lock = [IO.File]::Open((Join-Path $installDirectory 'install.lock'), 'OpenOrCreate', 'Write', 'None')
} catch {
    throw "Could not lock the installation. Retry after any other installer finishes. $_"
}
$protocols = [Net.ServicePointManager]::SecurityProtocol
$tls12 = [Net.SecurityProtocolType]::Tls12
try {
    if ($PSVersionTable.PSVersion.Major -eq 5 -and $protocols -ne 0 -and -not ($protocols -band $tls12)) {
        [Net.ServicePointManager]::SecurityProtocol = $protocols -bor $tls12
    }
    Install-Termnav
} finally {
    $lock.Dispose()
    if ([Net.ServicePointManager]::SecurityProtocol -ne $protocols) {
        [Net.ServicePointManager]::SecurityProtocol = $protocols
    }
}
Write-Host 'Run termnav --version to check the installation.'
