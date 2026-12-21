[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Prefix,
    [string]$Assets,
    [switch]$Experimental,
    [ValidatePattern('\A[0-9a-fA-F]{64}\z')]
    [string]$Sha256
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

# Flat archive entry allowlist and install order (executable first so a busy old
# executable fails the update before any other owned file moves).
$ArchiveEntries = @('pi-aot.exe', 'adapter/main.js', 'LICENSE', 'THIRD-PARTY-NOTICES.txt')
$InstallOrder = @('pi-aot.exe', 'adapter\main.js', 'LICENSE', 'THIRD-PARTY-NOTICES.txt')
$TargetMachines = @{
    'windows-x64'   = 0x8664
    'windows-arm64' = 0xAA64
}

function Get-HostTarget {
    $arch = $null
    try {
        $arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    } catch {
        if ($env:PROCESSOR_ARCHITEW6432) {
            $arch = $env:PROCESSOR_ARCHITEW6432
        } else {
            $arch = $env:PROCESSOR_ARCHITECTURE
        }
    }
    switch ($arch.ToLowerInvariant()) {
        'x64'   { return 'windows-x64' }
        'amd64' { return 'windows-x64' }
        'arm64' { return 'windows-arm64' }
        default { throw "Unsupported Windows architecture '$arch'; only windows-x64 and windows-arm64 are supported." }
    }
}

function Assert-NotReparse {
    param([string]$Path)
    if (Test-Path -LiteralPath $Path) {
        $item = Get-Item -LiteralPath $Path -Force
        if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Refusing to operate through a reparse point: $Path"
        }
    }
}

function Read-ExpectedChecksum {
    param([string]$ChecksumPath, [string]$ArchiveName)
    if (-not (Test-Path -LiteralPath $ChecksumPath -PathType Leaf)) {
        throw "Missing checksum file: $ChecksumPath"
    }
    $content = [System.IO.File]::ReadAllText($ChecksumPath)
    $lines = @($content -split "`r?`n" | Where-Object { $_ -ne '' })
    if ($lines.Count -ne 1) {
        throw "Checksum file must contain exactly one line: $ChecksumPath"
    }
    $match = [System.Text.RegularExpressions.Regex]::Match($lines[0], '^([0-9A-Fa-f]{64})  ([^\r\n]+)$')
    if (-not $match.Success) {
        throw "Malformed checksum file; expected '<hex>  <filename>': $ChecksumPath"
    }
    if ($match.Groups[2].Value -cne $ArchiveName) {
        throw "Checksum file names '$($match.Groups[2].Value)', expected '$ArchiveName'"
    }
    return $match.Groups[1].Value.ToLowerInvariant()
}

function Get-FileSha256 {
    param([string]$Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $stream = [System.IO.File]::OpenRead($Path)
    try {
        $hash = $sha.ComputeHash($stream)
    } finally {
        $stream.Dispose()
        $sha.Dispose()
    }
    return ([System.BitConverter]::ToString($hash) -replace '-', '').ToLowerInvariant()
}

function Get-PeMachine {
    param([string]$Path)
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    if ($bytes.Length -lt 0x40) {
        throw "Not a PE executable: $Path"
    }
    if ($bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
        throw "Not a PE executable: $Path"
    }
    $offset = [System.BitConverter]::ToInt32($bytes, 0x3C)
    if ($offset -lt 0 -or $offset + 6 -gt $bytes.Length) {
        throw "Invalid PE header: $Path"
    }
    if ($bytes[$offset] -ne 0x50 -or $bytes[$offset + 1] -ne 0x45 -or
        $bytes[$offset + 2] -ne 0 -or $bytes[$offset + 3] -ne 0) {
        throw "Invalid PE signature: $Path"
    }
    return [System.BitConverter]::ToUInt16($bytes, $offset + 4)
}

function Expand-ArchiveSafely {
    param([string]$ArchivePath, [string]$Destination)
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($ArchivePath)
    try {
        $seen = @{}
        $entries = @{}
        foreach ($entry in $zip.Entries) {
            $name = $entry.FullName
            if ([string]::IsNullOrEmpty($name) -or $name.Contains('\') -or
                $name.Contains(':') -or $name.StartsWith('/')) {
                throw "Unsafe archive entry path: $name"
            }
            $segments = $name.Split('/')
            foreach ($segment in $segments) {
                if ($segment -eq '' -or $segment -eq '.' -or $segment -eq '..') {
                    throw "Unsafe archive entry path: $name"
                }
            }
            $normalized = ($segments -join '/')
            if ($ArchiveEntries -cnotcontains $normalized) {
                throw "Unexpected archive entry: $normalized"
            }
            if ($seen.ContainsKey($normalized)) {
                throw "Duplicate archive entry: $normalized"
            }
            $seen[$normalized] = $true
            $entries[$normalized] = $entry
        }
        foreach ($required in $ArchiveEntries) {
            if (-not $seen.ContainsKey($required)) {
                throw "Archive is missing required entry: $required"
            }
        }
        New-Item -ItemType Directory -Path $Destination -Force | Out-Null
        Assert-NotReparse $Destination
        $root = [System.IO.Path]::GetFullPath($Destination)
        if (-not $root.EndsWith([string][System.IO.Path]::DirectorySeparatorChar)) {
            $root = $root + [System.IO.Path]::DirectorySeparatorChar
        }
        foreach ($name in $ArchiveEntries) {
            $entry = $entries[$name]
            $mode = ($entry.ExternalAttributes -shr 16) -band 0xF000
            if ($mode -eq 0xA000) {
                throw "Archive entry is a symbolic link: $name"
            }
            $relative = $name -replace '/', '\'
            $target = [System.IO.Path]::GetFullPath([System.IO.Path]::Combine($Destination, $relative))
            if (-not $target.StartsWith($root, [System.StringComparison]::OrdinalIgnoreCase)) {
                throw "Archive entry escapes destination: $name"
            }
            $parent = Split-Path -Parent $target
            if (-not (Test-Path -LiteralPath $parent)) {
                New-Item -ItemType Directory -Path $parent -Force | Out-Null
            }
            Assert-NotReparse $parent
            if (Test-Path -LiteralPath $target) {
                Assert-NotReparse $target
            }
            $sourceStream = $entry.Open()
            $targetStream = [System.IO.File]::Open(
                $target,
                [System.IO.FileMode]::CreateNew,
                [System.IO.FileAccess]::Write,
                [System.IO.FileShare]::None
            )
            try {
                $sourceStream.CopyTo($targetStream)
            } finally {
                $targetStream.Dispose()
                $sourceStream.Dispose()
            }
            Assert-NotReparse $target
        }
    } finally {
        $zip.Dispose()
    }
}

function Install-PiAot {
    if ([string]::IsNullOrWhiteSpace($Prefix)) {
        throw 'Prefix is required.'
    }
    if ([string]::IsNullOrWhiteSpace($Assets)) {
        throw 'Assets directory is required (-Assets DIR); no download targets are published for this build.'
    }
    $prefixFull = [System.IO.Path]::GetFullPath($Prefix)
    if ($prefixFull.Length -gt 3) {
        $prefixFull = $prefixFull.TrimEnd([char[]]@('\', '/'))
    }
    Assert-NotReparse $prefixFull
    $assetsFull = [System.IO.Path]::GetFullPath($Assets)
    if (-not (Test-Path -LiteralPath $assetsFull -PathType Container)) {
        throw "Assets directory not found: $assetsFull"
    }
    $target = Get-HostTarget
    $registry = Get-Content -LiteralPath (Join-Path $PSScriptRoot '..\release\targets.json') -Raw | ConvertFrom-Json
    $record = $registry.targets.$target
    if ($registry.schema -ne 1 -or $record.qualified -isnot [bool]) {
        throw "Invalid target registry entry: $target"
    }
    if (-not $record.qualified) {
        if (-not $Experimental -or $record.experimental -isnot [bool] -or -not $record.experimental) {
            throw "Unqualified target: $target (experimental targets require -Experimental)"
        }
    }
    if ($record.PSObject.Properties['sha256']) {
        $trusted = $record.sha256
        if ($trusted -isnot [string] -or $trusted -cnotmatch '\A[0-9a-fA-F]{64}\z' -or
            ($Sha256 -and $Sha256 -ne $trusted)) {
            throw "Invalid or conflicting registry checksum for $target"
        }
    } elseif ($record.qualified -or -not $Sha256) {
        throw "Missing registry checksum for $target; experimental builds require an independently trusted -Sha256 HEX"
    } else {
        $trusted = $Sha256
    }
    $machine = $TargetMachines[$target]
    $archiveName = "pi-aot-$target.zip"
    $archivePath = Join-Path $assetsFull $archiveName
    $checksumPath = Join-Path $assetsFull ($archiveName + '.sha256')
    if (-not (Test-Path -LiteralPath $archivePath -PathType Leaf)) {
        throw "Missing archive: $archivePath"
    }
    Assert-NotReparse $archivePath
    Assert-NotReparse $checksumPath
    $expected = Read-ExpectedChecksum -ChecksumPath $checksumPath -ArchiveName $archiveName
    if ($trusted -ne $expected -or (Get-FileSha256 -Path $archivePath) -ne $expected) {
        throw "Checksum mismatch for $archiveName"
    }

    New-Item -ItemType Directory -Path $prefixFull -Force | Out-Null
    Assert-NotReparse $prefixFull
    $bin = Join-Path $prefixFull 'bin'
    if (-not (Test-Path -LiteralPath $bin)) {
        New-Item -ItemType Directory -Path $bin | Out-Null
    }
    Assert-NotReparse $bin
    $adapterDir = Join-Path $bin 'adapter'
    if (Test-Path -LiteralPath $adapterDir) {
        Assert-NotReparse $adapterDir
    }
    $marker = '.pi-aot-install.json'
    $markerPath = Join-Path $bin $marker
    Assert-NotReparse $markerPath
    $owned = $null
    if (Test-Path -LiteralPath $markerPath) {
        $owned = Get-Content -LiteralPath $markerPath -Raw | ConvertFrom-Json
    }
    foreach ($relative in $InstallOrder) {
        $dest = Join-Path $bin $relative
        Assert-NotReparse $dest
        if ((Test-Path -LiteralPath $dest) -and
            ($null -eq $owned -or $owned.$relative -ne (Get-FileSha256 -Path $dest))) {
            throw "Refusing foreign or modified file: $dest"
        }
    }

    $id = [System.Guid]::NewGuid().ToString('N')
    $stage = Join-Path $bin ('.pi-aot-stage-' + $id)
    $moved = @()
    $placed = @()
    $committed = $false
    try {
        New-Item -ItemType Directory -Path $stage | Out-Null
        Assert-NotReparse $stage
        Expand-ArchiveSafely -ArchivePath $archivePath -Destination $stage
        if ((Get-PeMachine (Join-Path $stage 'pi-aot.exe')) -ne $machine) {
            throw "Executable architecture does not match $target"
        }
        $hashes = @{}
        foreach ($relative in $InstallOrder) {
            $hashes[$relative] = Get-FileSha256 -Path (Join-Path $stage $relative)
        }
        $hashes | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $stage $marker) -Encoding UTF8
        $order = $InstallOrder + @($marker)
        foreach ($relative in $order) {
            $destination = Join-Path $bin $relative
            Assert-NotReparse $destination
            if (Test-Path -LiteralPath $destination -PathType Leaf) {
                $backup = Join-Path $bin ('.pi-aot-backup-' + $id + '-' + ($relative -replace '[\\/]', '_'))
                Move-Item -LiteralPath $destination -Destination $backup
                $moved += @{ Destination = $destination; Backup = $backup }
            }
        }
        foreach ($relative in $order) {
            $source = Join-Path $stage $relative
            $destination = Join-Path $bin $relative
            $parent = Split-Path -Parent $destination
            if (-not (Test-Path -LiteralPath $parent)) {
                New-Item -ItemType Directory -Path $parent | Out-Null
                Assert-NotReparse $parent
            }
            Move-Item -LiteralPath $source -Destination $destination
            $placed += $destination
        }
        $committed = $true
    } catch {
        foreach ($path in $placed) {
            if (Test-Path -LiteralPath $path) {
                Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
            }
        }
        for ($i = $moved.Count - 1; $i -ge 0; $i--) {
            $record = $moved[$i]
            if (Test-Path -LiteralPath $record.Backup) {
                Move-Item -LiteralPath $record.Backup -Destination $record.Destination -Force -ErrorAction SilentlyContinue
            }
        }
        throw
    } finally {
        if (Test-Path -LiteralPath $stage) {
            Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
        }
        if ($committed) {
            foreach ($record in $moved) {
                if (Test-Path -LiteralPath $record.Backup) {
                    Remove-Item -LiteralPath $record.Backup -Force -ErrorAction SilentlyContinue
                }
            }
        }
    }
    Write-Output "Installed pi-aot to $bin"
}

try {
    Install-PiAot
    exit 0
} catch {
    [Console]::Error.WriteLine('pi-aot install failed: ' + $_.Exception.Message)
    exit 1
}
