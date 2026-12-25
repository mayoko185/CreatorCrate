#requires -Version 5.1

<#
.SYNOPSIS
    Builds the CreatorCrate Companion installer for Windows x64.

.DESCRIPTION
    1. Builds the release program from the locked dependencies.
    2. Copies it to a staging folder and checks it: architecture, version, and that it needs
       no files that the installer doesn't bring.
    3. Compiles CreatorCrate.Companion.iss with Inno Setup.

    Never installs, registers or starts anything. The version comes from Cargo.toml.

    Needs Rust with the MSVC toolchain and Inno Setup 6.7 or later. An active CARGO_HOME or
    CARGO_TARGET_DIR is respected.

.PARAMETER OutputDirectory
    Where the installer goes. The default, dist\installer, is ignored by Git.

.PARAMETER StagingDirectory
    Where the program is checked. It may contain nothing but an earlier copy.

.PARAMETER ToolchainBin
    A folder with cargo.exe and rustc.exe to use instead of those on the PATH. Only applies to
    this run.

.PARAMETER IsccPath
    ISCC.exe, if it isn't found on its own.

.PARAMETER Offline
    Keeps cargo from using the network.

.PARAMETER StageOnly
    Stops after step 2. Doesn't need Inno Setup.

.EXAMPLE
    .\helper\companion\installer\build-installer.ps1
#>
[CmdletBinding()]
param(
    [string]$OutputDirectory,
    [string]$StagingDirectory,
    [string]$ToolchainBin,
    [string]$IsccPath,
    [switch]$Offline,
    [switch]$StageOnly
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$companionRoot = Split-Path -Parent $PSScriptRoot
$repositoryRoot = Split-Path -Parent (Split-Path -Parent $companionRoot)
$manifest = Join-Path $companionRoot 'src-tauri\Cargo.toml'
$programName = 'creatorcrate-companion.exe'

function Resolve-Folder {
    param([string]$Path, [string]$Default)

    if (-not $Path) { $Path = $Default }
    $full = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path).TrimEnd('\')
    $published = Join-Path $repositoryRoot 'downloads'
    if ("$full\".StartsWith("$published\", [StringComparison]::OrdinalIgnoreCase)) {
        throw "'$full' is inside the published downloads folder. Choose another one."
    }
    return $full
}

function Invoke-Tool {
    param([string]$Path, [string[]]$Arguments)

    # Tools report progress on standard error, which must not count as a failure.
    $ErrorActionPreference = 'Continue'
    & $Path @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$(Split-Path -Leaf $Path) failed with exit code $LASTEXITCODE."
    }
}

function Find-Iscc {
    if ($IsccPath) {
        if (-not (Test-Path -LiteralPath $IsccPath -PathType Leaf)) {
            throw "There is no ISCC.exe at '$IsccPath'."
        }
        return (Resolve-Path -LiteralPath $IsccPath).ProviderPath
    }
    $command = Get-Command 'ISCC.exe' -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($command) { return $command.Source }

    # The folder name may contain the version.
    $parents = @(${env:ProgramFiles(x86)}, $env:ProgramFiles)
    if ($env:LOCALAPPDATA) { $parents += Join-Path $env:LOCALAPPDATA 'Programs' }
    $found = $parents | Where-Object { $_ -and (Test-Path -LiteralPath $_) } |
        ForEach-Object { Get-ChildItem -LiteralPath $_ -Directory -Filter 'Inno Setup*' } |
        ForEach-Object { Join-Path $_.FullName 'ISCC.exe' } |
        Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } |
        Sort-Object { [version](Get-Item -LiteralPath $_).VersionInfo.ProductVersion.Trim() } -Descending |
        Select-Object -First 1
    if ($found) { return $found }

    throw ('Inno Setup was not found. Install version 6.7 or later from https://jrsoftware.org/isdl.php, ' +
        'or pass the path of ISCC.exe with -IsccPath. -StageOnly builds and checks the program without it.')
}

# When the source was committed, in seconds since 1970. $null if that can't be told.
function Get-SourceTime {
    if ($env:SOURCE_DATE_EPOCH) { return [long]$env:SOURCE_DATE_EPOCH }
    $git = Get-Command 'git.exe' -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $git) { return $null }
    $ErrorActionPreference = 'Continue'
    $time = & $git.Source -C $companionRoot log -1 '--format=%ct' 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $time) { return $null }
    return [long]$time
}

# What the header of a program says, and the names of the libraries it needs.
function Read-Program {
    param([string]$Path)

    $bytes = [IO.File]::ReadAllBytes($Path)
    if ([BitConverter]::ToUInt16($bytes, 0) -ne 0x5A4D) { throw "'$Path' is not a program." }
    $header = [BitConverter]::ToInt32($bytes, 0x3C)
    if ([BitConverter]::ToUInt32($bytes, $header) -ne 0x4550) { throw "'$Path' is not a program." }
    $machine = [BitConverter]::ToUInt16($bytes, $header + 4)
    if ($machine -ne 0x8664) { throw "'$Path' was not built for x64." }
    $sectionCount = [BitConverter]::ToUInt16($bytes, $header + 6)
    $optional = $header + 24
    $sections = $optional + [BitConverter]::ToUInt16($bytes, $header + 20)

    # Turns the address of something in memory into its position in the file.
    $locate = {
        param([uint32]$Address)
        for ($index = 0; $index -lt $sectionCount; $index++) {
            $section = $sections + 40 * $index
            $start = [BitConverter]::ToUInt32($bytes, $section + 12)
            $size = [BitConverter]::ToUInt32($bytes, $section + 16)
            if ($Address -ge $start -and $Address -lt $start + $size) {
                return [int]($Address - $start + [BitConverter]::ToUInt32($bytes, $section + 20))
            }
        }
        throw "'$Path' is damaged."
    }

    $libraries = @()
    # Entry 1 lists the libraries it needs at once, entry 13 those it loads later.
    foreach ($table in @(@{ Entry = 1; Size = 20; Name = 12 }, @{ Entry = 13; Size = 32; Name = 4 })) {
        $address = [BitConverter]::ToUInt32($bytes, $optional + 112 + 8 * $table.Entry)
        if ($address -eq 0) { continue }
        $position = & $locate $address
        while (($name = [BitConverter]::ToUInt32($bytes, $position + $table.Name)) -ne 0) {
            $start = & $locate $name
            $end = [Array]::IndexOf($bytes, [byte]0, $start)
            $libraries += [Text.Encoding]::ASCII.GetString($bytes, $start, $end - $start)
            $position += $table.Size
        }
    }
    return [pscustomobject]@{
        IsWindowed = [BitConverter]::ToUInt16($bytes, $optional + 68) -eq 2
        Libraries  = $libraries
    }
}

function Test-StagedProgram {
    param([string]$Path, [string]$Version)

    $program = Read-Program $Path
    if (-not $program.IsWindowed) {
        throw 'The staged program would open a console window. Is it a debug build?'
    }
    $staged = (Get-Item -LiteralPath $Path).VersionInfo.FileVersion
    if ($staged -ne $Version) {
        throw "The staged program has version '$staged' instead of '$Version'."
    }
    # These aren't part of Windows, so they would be missing on some computers.
    $missing = @($program.Libraries | Where-Object { $_ -match '^(vcruntime|msvcp|concrt|WebView2Loader)' })
    if ($missing) {
        throw "The staged program needs $($missing -join ', '), which the installer doesn't bring."
    }
}

$output = Resolve-Folder $OutputDirectory (Join-Path $companionRoot 'dist\installer')
$staging = Resolve-Folder $StagingDirectory (Join-Path $companionRoot 'dist\staging')
if ($output -eq $staging) { throw 'The installer needs another folder than the staged program.' }
if (Test-Path -LiteralPath $staging) {
    $unexpected = @(Get-ChildItem -LiteralPath $staging -Force | Where-Object Name -ne $programName)
    if ($unexpected) {
        throw "'$staging' contains something else, for example '$($unexpected[0].Name)'. Choose another folder."
    }
}
# Both before the build, because that takes minutes.
foreach ($scale in 100, 125, 150, 175, 200, 225, 250) {
    foreach ($picture in "sidebar-$scale.png", "header-$scale.png") {
        if (-not (Test-Path -LiteralPath (Join-Path $PSScriptRoot "branding\$picture") -PathType Leaf)) {
            throw "branding\$picture is missing. branding\generate-branding.ps1 draws it."
        }
    }
}
$iscc = if ($StageOnly) { $null } else { Find-Iscc }

$variables = 'PATH', 'CARGO_ENCODED_RUSTFLAGS', 'TAURI_CONFIG', 'STATIC_VCRUNTIME'
$before = @{}
foreach ($name in $variables) { $before[$name] = [Environment]::GetEnvironmentVariable($name) }
try {
    if ($ToolchainBin) {
        $bin = (Resolve-Path -LiteralPath $ToolchainBin).ProviderPath
        $env:PATH = "$bin;$env:PATH"
    }
    $cargo = Get-Command 'cargo.exe' -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $cargo) {
        throw 'cargo.exe was not found. Install Rust, or pass its folder with -ToolchainBin.'
    }
    $cargo = $cargo.Source
    # Neither may change what is built.
    Remove-Item Env:TAURI_CONFIG, Env:STATIC_VCRUNTIME -ErrorAction SilentlyContinue

    $locked = @('--manifest-path', $manifest, '--locked')
    if ($Offline) { $locked += '--offline' }
    $metadata = Invoke-Tool $cargo (@('metadata', '--format-version', '1', '--no-deps') + $locked) |
        ConvertFrom-Json
    $package = $metadata.packages | Where-Object name -eq 'creatorcrate-companion'
    $version = $package.version

    # The program would otherwise contain the folders of this computer, and the time of the build.
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $env:CARGO_ENCODED_RUSTFLAGS = @(
        "--remap-path-prefix=$cargoHome=cargo",
        "--remap-path-prefix=$companionRoot=companion",
        '-Clink-arg=/Brepro'
    ) -join [char]0x1F

    Write-Host "Building CreatorCrate Companion $version..."
    # Tauri's own command line builds releases with this feature, too.
    Invoke-Tool $cargo (@('build', '--release', '--bin', 'creatorcrate-companion',
            '--features', 'tauri/custom-protocol') + $locked)
    $built = Join-Path $metadata.target_directory "release\$programName"
}
finally {
    foreach ($name in $variables) { [Environment]::SetEnvironmentVariable($name, $before[$name]) }
}

New-Item -ItemType Directory -Force -Path $staging | Out-Null
$staged = Join-Path $staging $programName
Copy-Item -LiteralPath $built -Destination $staged -Force
# The installer contains this time, so the same source always results in the same installer.
$sourceTime = Get-SourceTime
if ($null -ne $sourceTime) {
    (Get-Item -LiteralPath $staged).LastWriteTimeUtc =
        [DateTimeOffset]::FromUnixTimeSeconds($sourceTime).UtcDateTime
}
Test-StagedProgram $staged $version
Write-Host "Staged and checked: $staged"
if ($StageOnly) { return }

New-Item -ItemType Directory -Force -Path $output | Out-Null
Write-Host "Compiling the installer with $iscc..."
Invoke-Tool $iscc @(
    '/Qp',
    "/DMyAppVersion=$version",
    "/DStagingDir=$staging",
    "/DInstallerOutputDir=$output",
    (Join-Path $PSScriptRoot 'CreatorCrate.Companion.iss')
)

$installer = Get-Item -LiteralPath (Join-Path $output "CreatorCrate.Companion-$version-x64-Setup.exe")
[pscustomobject]@{
    Installer = $installer.FullName
    Version   = $version
    Bytes     = $installer.Length
    Sha256    = (Get-FileHash -Algorithm SHA256 -LiteralPath $installer.FullName).Hash
}
