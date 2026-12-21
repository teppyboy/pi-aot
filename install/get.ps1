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

    $src = 'https://raw.githubusercontent.com/teppyboy/pi-aot/8f3cafd2350d29e93576416d8bd042abc53e784b'
    $url = "https://github.com/teppyboy/pi-aot/releases/download/v0.1.0/pi-aot-$target.zip"
    $prefix = Join-Path $env:LOCALAPPDATA 'Programs\pi-aot'
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        New-Item -ItemType Directory -Path "$tmp\install", "$tmp\release" | Out-Null
        $pins = @{
            'install/install.ps1' = '66a1abaa76878be052975c66bb6fb80142b1da01cdb1c81efef602bd2f276b46'
            'release/targets.json' = '60da2a5f058ec8a8e7d68a69378f2d81bd91358f72045d380faa5bbeaffe5b5d'
        }
        foreach ($file in $pins.Keys) {
            $path = Join-Path $tmp $file
            Invoke-WebRequest -UseBasicParsing -Uri "$src/$file" -OutFile $path
            if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $pins[$file]) {
                throw "Checksum mismatch: $file"
            }
        }
        foreach ($asset in $url, "$url.sha256") {
            Invoke-WebRequest -UseBasicParsing -Uri $asset -OutFile (Join-Path $tmp ($asset.Split('/')[-1]))
        }
        & "$tmp\install\install.ps1" -Prefix $prefix -Assets $tmp -Experimental
        if ($LASTEXITCODE -ne 0) { throw 'Pi AOT installation failed.' }
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force
    }
}
