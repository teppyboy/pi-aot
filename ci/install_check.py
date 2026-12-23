"""Offline bootstrap acceptance for a verified native candidate, never qualification."""

import json
import os
import shutil
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# Persist the synthetic User Environment key across independent PowerShell processes.
_WINDOWS = r'''
$ErrorActionPreference = 'Stop'
function Read-Host { 'yes' }
function Invoke-RestMethod([uri]$Uri) {
    Get-Content -Raw -LiteralPath (Join-Path $env:STAGE 'latest') | ConvertFrom-Json
}
function Invoke-WebRequest([switch]$UseBasicParsing, [uri]$Uri, $OutFile) {
    Copy-Item -LiteralPath (Join-Path $env:STAGE $Uri.Segments[-1]) -Destination $OutFile
}
$keyFile = Join-Path $env:HOME 'user-path'
$userKey = [pscustomobject]@{}
$userKey | Add-Member ScriptMethod GetValue { [IO.File]::ReadAllText($keyFile) }
$userKey | Add-Member ScriptMethod GetValueKind { [Microsoft.Win32.RegistryValueKind]::ExpandString }
$userKey | Add-Member ScriptMethod SetValue { [IO.File]::WriteAllText($keyFile, $args[1]) }
$userKey | Add-Member ScriptMethod Dispose {}
'''
_CHECK = r'''
$expected = Join-Path $env:LOCALAPPDATA 'Programs\pi-aot\bin'
if (@($env:Path.Split(';') | Where-Object { $_ -eq $expected }).Count -ne 1 -or
    (Get-Command pi-aot.exe -CommandType Application).Source -ne (Join-Path $expected 'pi-aot.exe')) {
    throw 'Incorrect pi-aot PATH'
}
'''


def _stage(archive: Path, digest: str, stage: Path, suffix: str) -> str:
    stage.mkdir()
    installer = ROOT / 'install' / f'install.{suffix}'
    for file in (archive, archive.with_suffix('.zip.sha256')):
        shutil.copyfile(file, stage / file.name)
    # Git for Windows can check out CRLF; bootstrap pins Git blob bytes.
    (stage / installer.name).write_bytes(installer.read_bytes().replace(b'\r\n', b'\n'))
    script = installer.with_name(f'get.{suffix}').read_text(encoding='utf-8')
    target = archive.stem.removeprefix('pi-aot-')
    (stage / 'latest').write_text(json.dumps({
        'tag_name': 'v0.0.0', 'draft': False, 'prerelease': False,
        'assets': [{'name': archive.name, 'digest': 'sha256:' + digest}],
    }))
    record = {'qualified': False, 'experimental': True, 'sha256': digest}
    registry = json.dumps({'schema': 1, 'targets': {target: record}}).encode()
    (stage / 'targets.json').write_bytes(registry)
    if suffix == 'sh':
        # The production Linux x64 branch expects a qualified release.
        return 'curl() { cp "$STAGE/${4##*/}" "$6"; }\n' + script.replace(
            '        set --\n', '        set -- --experimental\n')
    key = "[Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')"
    if script.count(key) != 1:
        raise ValueError('Unexpected bootstrap registry access')
    return _WINDOWS + script.replace(key, '$userKey') + _CHECK


def install(archive: Path, digest: str, root: Path, env: dict) -> Path:
    home = root / 'home'
    home.mkdir(parents=True)
    stage = root / 'assets'
    env = dict(env, HOME=str(home), USERPROFILE=str(home), STAGE=str(stage), SHELL='sh')
    if os.name == 'nt':
        env['LOCALAPPDATA'] = str(home / 'Local')
        (home / 'user-path').write_text('%USERPROFILE%\\existing', encoding='utf-8')
        manager = home / 'Local/Programs/pi-aot/bin/pi-aot.exe'
        script = _stage(archive, digest, stage, 'ps1')
        shell = ['pwsh', '-NoProfile', '-NonInteractive', '-Command']
        probe = _WINDOWS + r'''
$raw = [IO.File]::ReadAllText($keyFile)
if (!$raw.StartsWith('%USERPROFILE%\existing;')) { throw 'Lost original PATH' }
$env:Path += ';' + [Environment]::ExpandEnvironmentVariables($raw)
''' + _CHECK
        arguments = []
    else:
        manager = home / '.local/opt/pi-aot/bin/pi-aot'
        script = _stage(archive, digest, stage, 'sh')
        shell = ['sh', '-ec']
        arguments = ['get.sh', '--experimental']
        probe = '. "$HOME/.profile"; test "$(command -v pi-aot)" = "$HOME/.local/opt/pi-aot/bin/pi-aot"'
    adapter = manager.parent / 'adapter/main.js'
    for attempt in range(2):
        if attempt:
            adapter.unlink()  # A no-op reinstall must not pass.
        result = subprocess.run([*shell, script, *arguments], env=env, cwd=root,
                                stdout=subprocess.PIPE if attempt else None)
        if attempt and result.returncode:
            print(result.stdout.decode(errors='replace'), flush=True)
        result.check_returncode()
        if attempt and b'Added pi-aot to' in result.stdout:
            raise RuntimeError('Reinstall repeated the PATH notice')
        subprocess.run([*shell, probe], env=env, cwd=root, check=True)
    if not adapter.is_file():
        raise RuntimeError('Reinstall did not restore adapter')
    return manager
