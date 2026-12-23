& {
    $ErrorActionPreference = 'Stop'
    if (-not $env:LOCALAPPDATA) { throw 'Run this installer on Windows.' }
    $arch = $env:PROCESSOR_ARCHITEW6432
    if (-not $arch) { $arch = $env:PROCESSOR_ARCHITECTURE }
    switch ($arch) {
        'AMD64' { $target = 'windows-x64' }
        'ARM64' { $target = 'windows-arm64' }
        default { throw "Unsupported Windows architecture: $arch" }
    }

    if ((Read-Host "Install the experimental $target build? [y/N]") -notin @('y', 'yes')) { return }

    function Add-BinPath([string]$value, [bool]$expand) {
        foreach ($entry in $value.Split(';')) {
            if ($expand) { $entry = [Environment]::ExpandEnvironmentVariables($entry) }
            if ($entry.Trim().Trim('"').Replace('/', '\').TrimEnd('\') -eq $bin) { return $value }
        }
        if ($value -and !$value.EndsWith(';')) { $value += ';' }
        return $value + $bin
    }

    $release = Invoke-RestMethod -Uri 'https://api.github.com/repos/teppyboy/pi-aot/releases/latest'
    $tag = $release.tag_name
    if ($release.draft -ne $false -or $release.prerelease -ne $false -or $tag -cnotmatch '\Av[0-9]+\.[0-9]+\.[0-9]+\z') {
        throw 'Invalid stable release.'
    }
    $src = "https://raw.githubusercontent.com/teppyboy/pi-aot/$tag"
    $url = "https://github.com/teppyboy/pi-aot/releases/download/$tag/pi-aot-$target.zip"
    $prefix = Join-Path $env:LOCALAPPDATA 'Programs\pi-aot'
    $bin = Join-Path $prefix 'bin'
    if ($bin.Contains(';')) { throw 'Cannot add a directory containing ; to PATH.' }
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        New-Item -ItemType Directory -Path "$tmp\install", "$tmp\release" | Out-Null
        foreach ($file in 'install/install.ps1', 'release/targets.json') {
            Invoke-WebRequest -UseBasicParsing -Uri "$src/$file" -OutFile (Join-Path $tmp $file)
        }
        if ((Get-FileHash -LiteralPath "$tmp\install\install.ps1" -Algorithm SHA256).Hash -ne '66a1abaa76878be052975c66bb6fb80142b1da01cdb1c81efef602bd2f276b46') {
            throw 'Checksum mismatch: install/install.ps1'
        }
        $expected = (Get-Content -Raw -LiteralPath "$tmp\release\targets.json" | ConvertFrom-Json).targets.$target.sha256
        $zip = @($release.assets | Where-Object { $_.name -ceq "pi-aot-$target.zip" })
        if ($zip.Count -ne 1 -or $expected -cnotmatch '\A[0-9a-f]{64}\z' -or $zip[0].digest -cne "sha256:$expected") {
            throw 'Release asset does not match registry.'
        }
        foreach ($asset in $url, "$url.sha256") {
            Invoke-WebRequest -UseBasicParsing -Uri $asset -OutFile (Join-Path $tmp ($asset.Split('/')[-1]))
        }
        & "$tmp\install\install.ps1" -Prefix $prefix -Assets $tmp -Experimental
        if ($LASTEXITCODE -ne 0) { throw 'Pi AOT installation failed.' }

        $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
        try {
            $raw = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            $kind = if ($null -eq $raw) { [Microsoft.Win32.RegistryValueKind]::ExpandString } else { $key.GetValueKind('Path') }
            if ($kind.ToString() -notin 'String', 'ExpandString') { throw 'Unexpected user PATH registry type.' }
            $updated = Add-BinPath $raw ($kind -eq 'ExpandString')
            if ($updated -cne $raw) {
                $key.SetValue('Path', $updated, $kind)
                if ((Add-BinPath $env:Path $false) -cne $env:Path) {
                    Write-Host 'Added pi-aot to your user PATH. Sign out and back in to refresh other apps.'
                }
            }
        } finally {
            $key.Dispose()
        }
        $env:Path = Add-BinPath $env:Path $false
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force
    }
}
