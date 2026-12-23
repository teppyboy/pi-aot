use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ureq::ResponseExt;
use zip::ZipArchive;

use crate::model::{Compiler, Error, Result, Target};

const RELEASE_URL: &str = "https://api.github.com/repos/oven-sh/bun/releases/tags/canary";
const ASSET_PREFIX: &str = "https://api.github.com/repos/oven-sh/bun/releases/assets/";
const CACHE_SCHEMA: u32 = 1;
const MAX_RELEASE_BYTES: u64 = 256 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_EXECUTABLE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_TOTAL_UNCOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ENTRIES: usize = 64;
const MAX_METADATA_BYTES: u64 = 16 * 1024;
const MAX_REVISION_BYTES: usize = 4 * 1024;
const MAX_HELP_BYTES: usize = 512 * 1024;
const MAX_REDIRECTS: u32 = 4;
const HTTP_TIMEOUT: Duration = Duration::from_secs(300);
const PROCESS_TIMEOUT: Duration = Duration::from_secs(30);
const REQUIRED_BUILD_FLAGS: &[&str] = &[
    "--compile",
    "--aot",
    "--no-compile-function-source",
    "--aot-allow-code-from-disk",
    "--no-compile-autoload-bunfig",
    "--no-compile-autoload-dotenv",
    "--compile-autoload-package-json",
    "--minify-restructure",
];

struct AssetSpec {
    asset: String,
    entry: String,
    exe_name: &'static str,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CacheMetadata {
    schema: u32,
    asset: String,
    target: Target,
    archive_digest: String,
    executable_digest: String,
    revision: String,
}

pub fn fetch(target: &Target, dir: &Path) -> Result<Compiler> {
    fetch_authenticated(target, dir, None)
}

pub(crate) fn fetch_authenticated(
    target: &Target,
    dir: &Path,
    token: Option<&str>,
) -> Result<Compiler> {
    fetch_with(target, dir, &|url, limit| download_https(url, limit, token))
}

fn fetch_with(
    target: &Target,
    dir: &Path,
    download: &(dyn Fn(&str, u64) -> Result<Vec<u8>> + '_),
) -> Result<Compiler> {
    let spec = asset_spec(target)?;
    ensure_private_dir(dir)?;

    let release = download(RELEASE_URL, MAX_RELEASE_BYTES)?;
    let (id, archive_digest) = parse_release(&release, &spec.asset)?;

    if let Some(compiler) = try_cache(&spec, target, dir, &archive_digest)? {
        return Ok(compiler);
    }

    let archive = download(&format!("{ASSET_PREFIX}{id}"), MAX_ARCHIVE_BYTES)?;
    if archive.len() as u64 > MAX_ARCHIVE_BYTES {
        return Err(Error::new(
            "fetch",
            format!("compiler archive exceeds {MAX_ARCHIVE_BYTES} byte bound"),
        ));
    }
    let actual_digest = sha256_bytes(&archive);
    if actual_digest != archive_digest {
        return Err(Error::new(
            "fetch",
            format!(
                "checksum mismatch for {}: expected {archive_digest}, got {actual_digest}",
                spec.asset
            ),
        ));
    }

    let suffix = if cfg!(windows) { ".exe" } else { "" };
    let mut temp = tempfile::Builder::new()
        .prefix(".bun-fetch-")
        .suffix(suffix)
        .tempfile_in(dir)
        .map_err(|err| Error::new("fetch", format!("create staged compiler: {err}")))?;
    let executable_digest = extract_expected(&archive, &spec, temp.as_file_mut())?;
    temp.as_file()
        .sync_all()
        .map_err(|err| Error::new("fetch", format!("sync staged compiler: {err}")))?;
    set_executable(temp.path())?;
    let temp_path = temp.into_temp_path();

    let revision = check_revision(&temp_path)?;
    check_capabilities(&temp_path)?;

    let version = dir.join(&executable_digest);
    ensure_private_dir(&version)?;
    let exe_path = version.join(spec.exe_name);
    temp_path
        .persist(&exe_path)
        .map_err(|err| Error::new("fetch", format!("publish compiler: {err}")))?;

    let metadata = CacheMetadata {
        schema: CACHE_SCHEMA,
        asset: spec.asset.clone(),
        target: target.clone(),
        archive_digest: archive_digest.clone(),
        executable_digest: executable_digest.clone(),
        revision: revision.clone(),
    };
    let metadata_bytes = serde_json::to_vec_pretty(&metadata)
        .map_err(|err| Error::new("fetch", format!("encode cache metadata: {err}")))?;
    write_atomic(dir, "metadata.json", &metadata_bytes)?;

    Ok(Compiler {
        path: exe_path,
        revision,
        digest: executable_digest,
    })
}

fn download_https(url: &str, limit: u64, token: Option<&str>) -> Result<Vec<u8>> {
    let accept = if url == RELEASE_URL {
        "application/vnd.github+json"
    } else if url
        .strip_prefix(ASSET_PREFIX)
        .and_then(|id| id.parse::<std::num::NonZeroU64>().ok())
        .is_some()
    {
        "application/octet-stream"
    } else {
        return Err(Error::new("fetch", "invalid Canary API endpoint"));
    };
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .http_status_as_error(false)
        .redirect_auth_headers(ureq::config::RedirectAuthHeaders::Never)
        .max_redirects(MAX_REDIRECTS)
        .max_redirects_will_error(true)
        .timeout_global(Some(HTTP_TIMEOUT))
        .build();
    let agent: ureq::Agent = config.into();
    let mut request = agent.get(url).header("Accept", accept);
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let mut response = request
        .call()
        .map_err(|err| Error::new("fetch", format!("download failed: {err}")))?;
    if response.get_uri().scheme_str() != Some("https") {
        return Err(Error::new("fetch", "refusing non-HTTPS download response"));
    }
    let status = response.status().as_u16();
    if status != 200 {
        let resource = if url == RELEASE_URL {
            "metadata"
        } else {
            "asset"
        };
        let remaining = response
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
        let mut detail = format!("Canary {resource} returned HTTP {status}");
        if let Some(n) = remaining {
            detail.push_str(&format!("; API requests remaining: {n}"));
        }
        if remaining == Some(0) || status == 429 {
            detail.push_str("; rate limited, try again later");
        }
        crate::cli::diagnostic(&detail);
        return Err(Error::new("fetch", detail));
    }
    if let Some(length) = response.body().content_length() {
        if length > limit {
            return Err(Error::new(
                "fetch",
                format!("download exceeds {limit} byte bound"),
            ));
        }
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|err| Error::new("fetch", format!("download body failed: {err}")))?;
    if bytes.len() as u64 > limit {
        return Err(Error::new(
            "fetch",
            format!("download exceeds {limit} byte bound"),
        ));
    }
    Ok(bytes)
}

fn asset_spec(target: &Target) -> Result<AssetSpec> {
    let os = target.os.to_ascii_lowercase();
    let arch = target.arch.to_ascii_lowercase();
    let abi = target.abi.to_ascii_lowercase();
    let os_part = match os.as_str() {
        "linux" => "linux",
        "darwin" | "macos" | "mac" => "darwin",
        "windows" | "win32" | "win" => "windows",
        _ => {
            return Err(Error::new(
                "fetch",
                format!("unsupported target operating system {}", target.os),
            ))
        }
    };
    let arch_part = match arch.as_str() {
        "x64" | "x86_64" | "amd64" => "x64",
        "arm64" | "aarch64" => "aarch64",
        _ => {
            return Err(Error::new(
                "fetch",
                format!("unsupported target architecture {}", target.arch),
            ))
        }
    };
    let abi_part = match os_part {
        "linux" => match abi.as_str() {
            "" | "gnu" | "glibc" => "",
            "musl" => "-musl",
            _ => {
                return Err(Error::new(
                    "fetch",
                    format!("unsupported Linux ABI {}", target.abi),
                ))
            }
        },
        "darwin" | "windows" => match abi.as_str() {
            "" | "none" | "msvc" => "",
            _ => {
                return Err(Error::new(
                    "fetch",
                    format!("unsupported target ABI {}", target.abi),
                ))
            }
        },
        _ => unreachable!(),
    };
    let stem = format!("bun-{os_part}-{arch_part}{abi_part}");
    let exe_name = if os_part == "windows" {
        "bun.exe"
    } else {
        "bun"
    };
    Ok(AssetSpec {
        asset: format!("{stem}.zip"),
        entry: format!("{stem}/{exe_name}"),
        exe_name,
    })
}

fn parse_release(bytes: &[u8], name: &str) -> Result<(std::num::NonZeroU64, String)> {
    #[derive(Deserialize)]
    struct Release {
        assets: Vec<Asset>,
    }
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        id: std::num::NonZeroU64,
        digest: Option<String>,
    }

    if bytes.len() as u64 > MAX_RELEASE_BYTES {
        return Err(Error::new("fetch", "Canary release exceeds byte bound"));
    }
    let release: Release = serde_json::from_slice(bytes)
        .map_err(|err| Error::new("fetch", format!("invalid Canary release: {err}")))?;
    let mut matches = release.assets.iter().filter(|a| a.name == name);
    let asset = matches
        .next()
        .ok_or_else(|| Error::new("fetch", format!("missing Canary asset {name}")))?;
    if matches.next().is_some() || release.assets.iter().filter(|a| a.id == asset.id).count() != 1 {
        return Err(Error::new(
            "fetch",
            format!("ambiguous Canary asset {name}"),
        ));
    }
    let digest = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|d| is_sha256_hex(d))
        .ok_or_else(|| Error::new("fetch", format!("invalid SHA-256 digest for {name}")))?;
    Ok((asset.id, digest.to_ascii_lowercase()))
}

fn try_cache(
    spec: &AssetSpec,
    target: &Target,
    dir: &Path,
    archive_digest: &str,
) -> Result<Option<Compiler>> {
    let metadata_bytes = match fs::read(dir.join("metadata.json")) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Ok(None),
    };
    if metadata_bytes.len() as u64 > MAX_METADATA_BYTES {
        return Ok(None);
    }
    let metadata: CacheMetadata = match serde_json::from_slice(&metadata_bytes) {
        Ok(metadata) => metadata,
        Err(_) => return Ok(None),
    };
    if metadata.schema != CACHE_SCHEMA
        || metadata.asset != spec.asset
        || metadata.target != *target
        || metadata.archive_digest != archive_digest
        || !is_sha256_hex(&metadata.archive_digest)
        || !is_sha256_hex(&metadata.executable_digest)
    {
        return Ok(None);
    }
    let exe_path = dir.join(&metadata.executable_digest).join(spec.exe_name);
    if !is_regular_file(&exe_path) {
        return Ok(None);
    }
    let actual_digest = match sha256_file(&exe_path, MAX_EXECUTABLE_BYTES) {
        Ok(digest) => digest,
        Err(_) => return Ok(None),
    };
    if actual_digest != metadata.executable_digest {
        return Ok(None);
    }
    let revision = match check_revision(&exe_path) {
        Ok(revision) => revision,
        Err(_) => return Ok(None),
    };
    if revision != metadata.revision || check_capabilities(&exe_path).is_err() {
        return Ok(None);
    }
    Ok(Some(Compiler {
        path: exe_path,
        revision,
        digest: metadata.executable_digest,
    }))
}

fn extract_expected(archive_bytes: &[u8], spec: &AssetSpec, out: &mut File) -> Result<String> {
    if archive_bytes.is_empty() {
        return Err(Error::new("fetch", "compiler archive is empty"));
    }
    let mut archive = ZipArchive::new(Cursor::new(archive_bytes))
        .map_err(|err| Error::new("fetch", format!("invalid compiler archive: {err}")))?;
    let len = archive.len();
    if len == 0 || len > MAX_ENTRIES {
        return Err(Error::new(
            "fetch",
            "compiler archive has an unexpected entry count",
        ));
    }

    let mut seen = BTreeSet::new();
    let mut expected_index: Option<usize> = None;
    let mut expected_size = 0u64;
    let mut total_uncompressed = 0u64;
    for index in 0..len {
        let entry = archive
            .by_index(index)
            .map_err(|err| Error::new("fetch", format!("read archive entry: {err}")))?;
        let name = entry
            .name()
            .map_err(|_| Error::new("fetch", "compiler archive entry has an invalid name"))?
            .into_owned();
        validate_archive_name(&name, entry.is_dir())?;
        if !seen.insert(name.clone()) {
            return Err(Error::new(
                "fetch",
                format!("compiler archive has duplicate entry {name:?}"),
            ));
        }
        if entry.is_symlink() {
            return Err(Error::new(
                "fetch",
                format!("compiler archive contains link entry {name:?}"),
            ));
        }
        let size = entry.size();
        total_uncompressed = total_uncompressed
            .checked_add(size)
            .ok_or_else(|| Error::new("fetch", "compiler archive size overflow"))?;
        if total_uncompressed > MAX_TOTAL_UNCOMPRESSED_BYTES {
            return Err(Error::new(
                "fetch",
                format!(
                    "compiler archive exceeds {MAX_TOTAL_UNCOMPRESSED_BYTES} byte extraction bound"
                ),
            ));
        }
        if entry.is_dir() {
            continue;
        }
        if !entry.is_file() {
            return Err(Error::new(
                "fetch",
                format!("compiler archive contains special entry {name:?}"),
            ));
        }
        if let Some(mode) = entry.unix_mode() {
            let file_type = mode & 0o170000;
            if file_type != 0 && file_type != 0o100000 {
                return Err(Error::new(
                    "fetch",
                    format!("compiler archive contains non-regular entry {name:?}"),
                ));
            }
        }
        if name == spec.entry {
            if size == 0 {
                return Err(Error::new("fetch", "compiler executable is empty"));
            }
            if size > MAX_EXECUTABLE_BYTES {
                return Err(Error::new(
                    "fetch",
                    format!("compiler executable exceeds {MAX_EXECUTABLE_BYTES} byte bound"),
                ));
            }
            if expected_index.is_some() {
                return Err(Error::new(
                    "fetch",
                    format!(
                        "compiler archive contains duplicate expected executable {}",
                        spec.entry
                    ),
                ));
            }
            expected_index = Some(index);
            expected_size = size;
        } else if looks_executable(&name, entry.unix_mode()) {
            return Err(Error::new(
                "fetch",
                format!(
                    "compiler archive contains unexpected executable {name:?}; expected executable {}",
                    spec.entry
                ),
            ));
        }
    }

    let Some(index) = expected_index else {
        return Err(Error::new(
            "fetch",
            format!(
                "compiler archive does not contain expected executable {} for target architecture",
                spec.entry
            ),
        ));
    };
    let mut entry = archive
        .by_index(index)
        .map_err(|err| Error::new("fetch", format!("open compiler executable: {err}")))?;
    let mut hasher = Sha256::new();
    let mut written = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = entry
            .read(&mut buffer)
            .map_err(|err| Error::new("fetch", format!("extract compiler executable: {err}")))?;
        if count == 0 {
            break;
        }
        written = written
            .checked_add(count as u64)
            .ok_or_else(|| Error::new("fetch", "compiler executable size overflow"))?;
        if written > MAX_EXECUTABLE_BYTES || written > expected_size {
            return Err(Error::new(
                "fetch",
                format!("compiler executable exceeds {MAX_EXECUTABLE_BYTES} byte extraction bound"),
            ));
        }
        hasher.update(&buffer[..count]);
        out.write_all(&buffer[..count])
            .map_err(|err| Error::new("fetch", format!("write compiler executable: {err}")))?;
    }
    if written != expected_size {
        return Err(Error::new(
            "fetch",
            "compiler executable size does not match archive metadata",
        ));
    }
    Ok(hex_encode(&hasher.finalize()))
}

fn validate_archive_name(name: &str, is_dir: bool) -> Result<()> {
    if name.is_empty()
        || name.len() > 1024
        || name.starts_with('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains(':')
        || name.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return Err(Error::new("fetch", format!("unsafe archive path {name:?}")));
    }
    let trimmed = if is_dir {
        name.strip_suffix('/').unwrap_or(name)
    } else {
        name
    };
    if trimmed.is_empty() {
        return Err(Error::new("fetch", format!("unsafe archive path {name:?}")));
    }
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(Error::new("fetch", format!("unsafe archive path {name:?}")));
        }
    }
    Ok(())
}

fn looks_executable(name: &str, mode: Option<u32>) -> bool {
    if mode.is_some_and(|value| value & 0o111 != 0) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or("");
    if matches!(base, "bun" | "bun.exe" | "bunx" | "bunx.exe") {
        return true;
    }
    match base.rsplit_once('.') {
        Some((_, extension)) => matches!(
            extension,
            "exe" | "dll" | "so" | "dylib" | "bat" | "cmd" | "ps1" | "com" | "sh" | "scr" | "vbs"
        ),
        None => false,
    }
}

fn check_revision(exe: &Path) -> Result<String> {
    let (stdout, _stderr) = run_checked(exe, &["--revision"], MAX_REVISION_BYTES)?;
    if stdout.len() > MAX_REVISION_BYTES {
        return Err(Error::new(
            "fetch",
            "compiler revision output exceeds bound",
        ));
    }
    let text = std::str::from_utf8(&stdout)
        .map_err(|_| Error::new("fetch", "compiler revision output is not UTF-8"))?;
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || !trimmed.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(Error::new(
            "fetch",
            "compiler reported a malformed revision",
        ));
    }
    if !trimmed.to_ascii_lowercase().contains("canary") {
        return Err(Error::new(
            "fetch",
            format!("compiler revision is not an official canary build: {trimmed}"),
        ));
    }
    Ok(trimmed.to_string())
}

fn check_capabilities(exe: &Path) -> Result<()> {
    let (stdout, stderr) = run_checked(exe, &["build", "--help"], MAX_HELP_BYTES)?;
    let mut help = stdout;
    help.extend_from_slice(&stderr);
    let text = String::from_utf8_lossy(&help);
    for flag in REQUIRED_BUILD_FLAGS {
        if !help_contains_flag(&text, flag) {
            return Err(Error::new(
                "fetch",
                format!("compiler lacks required AOT capability {flag}"),
            ));
        }
    }
    Ok(())
}

fn help_contains_flag(help: &str, flag: &str) -> bool {
    help.split(|character: char| !(character.is_ascii_alphanumeric() || character == '-'))
        .any(|token| token == flag)
}

fn run_checked(exe: &Path, args: &[&str], max_output: usize) -> Result<(Vec<u8>, Vec<u8>)> {
    let scratch = tempfile::tempdir().map_err(|err| Error::new("fetch", err.to_string()))?;
    let mut child = Command::new(exe)
        .current_dir(scratch.path())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| Error::new("fetch", format!("start compiler: {err}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::new("fetch", "compiler stdout unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::new("fetch", "compiler stderr unavailable"))?;
    let stdout_handle = thread::spawn(move || read_limited(stdout, max_output));
    let stderr_handle = thread::spawn(move || read_limited(stderr, max_output));

    let deadline = Instant::now() + PROCESS_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(Error::new("fetch", "compiler check timed out"));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(Error::new("fetch", format!("wait for compiler: {err}")));
            }
        }
    };

    let stdout = stdout_handle
        .join()
        .map_err(|_| Error::new("fetch", "compiler stdout reader panicked"))?
        .map_err(|err| Error::new("fetch", format!("read compiler stdout: {err}")))?;
    let stderr = stderr_handle
        .join()
        .map_err(|_| Error::new("fetch", "compiler stderr reader panicked"))?
        .map_err(|err| Error::new("fetch", format!("read compiler stderr: {err}")))?;
    if !status.success() {
        return Err(Error::new(
            "fetch",
            format!("compiler check {:?} exited with {:?}", args, status.code()),
        ));
    }
    Ok((stdout, stderr))
}

fn read_limited<R: Read>(mut reader: R, limit: usize) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        if output.len().saturating_add(count) > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "compiler output exceeds limit",
            ));
        }
        output.extend_from_slice(&buffer[..count]);
    }
    Ok(output)
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(Error::new(
                    "fetch",
                    format!("compiler cache dir {} is not a directory", dir.display()),
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)
                .map_err(|err| Error::new("fetch", format!("create compiler cache dir: {err}")))?;
        }
        Err(err) => {
            return Err(Error::new(
                "fetch",
                format!("inspect compiler cache dir: {err}"),
            ))
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|err| Error::new("fetch", format!("secure compiler cache dir: {err}")))?;
    }
    Ok(())
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|err| Error::new("fetch", format!("mark compiler executable: {err}")))
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> Result<()> {
    Ok(())
}

fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)
        .map_err(|err| Error::new("fetch", format!("create cache metadata: {err}")))?;
    file.write_all(bytes)
        .map_err(|err| Error::new("fetch", format!("write cache metadata: {err}")))?;
    file.as_file()
        .sync_all()
        .map_err(|err| Error::new("fetch", format!("sync cache metadata: {err}")))?;
    file.persist(dir.join(name))
        .map_err(|err| Error::new("fetch", format!("publish cache metadata: {err}")))?;
    Ok(())
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_file() && !metadata.file_type().is_symlink())
        .unwrap_or(false)
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

fn sha256_file(path: &Path, limit: u64) -> Result<String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|err| Error::new("fetch", format!("inspect cached compiler: {err}")))?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Err(Error::new("fetch", "cached compiler is not a regular file"));
    }
    if metadata.len() > limit {
        return Err(Error::new("fetch", "cached compiler exceeds byte bound"));
    }
    let mut file = File::open(path)
        .map_err(|err| Error::new("fetch", format!("open cached compiler: {err}")))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|err| Error::new("fetch", format!("read cached compiler: {err}")))?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(count as u64)
            .ok_or_else(|| Error::new("fetch", "cached compiler size overflow"))?;
        if total > limit {
            return Err(Error::new("fetch", "cached compiler exceeds byte bound"));
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex_encode(&hasher.finalize()))
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::cell::Cell;
    use std::io::{Cursor, Write};
    use std::path::Path;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    const REVISION: &str = "1.5.1-canary.1+bf1961009";
    const FLAGS: &str = "--compile --aot --no-compile-function-source --aot-allow-code-from-disk --no-compile-autoload-bunfig --no-compile-autoload-dotenv --compile-autoload-package-json --minify-restructure";

    fn linux_x64() -> Target {
        Target {
            os: "linux".into(),
            arch: "x64".into(),
            abi: "gnu".into(),
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn fake_script(sentinel: &Path) -> Vec<u8> {
        fake_script_with(sentinel, REVISION, FLAGS)
    }

    fn fake_script_with(sentinel: &Path, revision: &str, flags: &str) -> Vec<u8> {
        format!(
            "#!/bin/sh\nprintf x >> '{}'\nif [ \"$1\" = \"--revision\" ]; then printf '%s\\n' '{}'; exit 0; fi\nif [ \"$1\" = \"build\" ] && [ \"$2\" = \"--help\" ]; then printf '%s\\n' '{}'; exit 0; fi\nexit 1\n",
            sentinel.display(),
            revision,
            flags
        )
        .into_bytes()
    }

    enum Item<'a> {
        File(&'a str, &'a [u8], u32),
        Link(&'a str, &'a str),
    }

    fn make_zip(items: &[Item<'_>]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for item in items {
            match item {
                Item::File(name, data, mode) => {
                    let options = SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored)
                        .unix_permissions(*mode);
                    writer.start_file(*name, options).unwrap();
                    writer.write_all(data).unwrap();
                }
                Item::Link(name, target) => {
                    let options = SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored);
                    writer.add_symlink(*name, *target, options).unwrap();
                }
            }
        }
        writer.finish().unwrap().into_inner()
    }

    fn release_json(name: &str, digest: &str) -> Vec<u8> {
        serde_json::json!({"assets": [
            {"name": "other", "id": 1, "digest": null},
            {"name": name, "id": 42, "digest": format!("sha256:{digest}"), "url": "https://invalid.example"}
        ]}).to_string().into_bytes()
    }

    fn synthetic_fetch(
        target: &Target,
        dir: &Path,
        archive: &[u8],
        digest_override: Option<String>,
    ) -> Result<Compiler> {
        let spec = asset_spec(target)?;
        let archive_hex = digest_override.unwrap_or_else(|| sha256_hex(archive));
        let release = release_json(&spec.asset, &archive_hex);
        let download = |url: &str, limit: u64| -> Result<Vec<u8>> {
            let bytes = if url == "https://api.github.com/repos/oven-sh/bun/releases/tags/canary" {
                release.clone()
            } else if url == "https://api.github.com/repos/oven-sh/bun/releases/assets/42" {
                archive.to_vec()
            } else {
                return Err(Error::new("test", format!("unexpected URL {url}")));
            };
            if bytes.len() as u64 > limit {
                return Err(Error::new("fetch", "synthetic download exceeds bound"));
            }
            Ok(bytes)
        };
        fetch_with(target, dir, &download)
    }

    #[test]
    fn rejects_invalid_release_assets() {
        use serde_json::{json, Value};
        let valid: Value =
            serde_json::from_slice(&release_json("target", &"a".repeat(64))).unwrap();
        for (key, value) in [
            ("name", json!("target.zip")),
            ("id", json!(1)),
            ("id", json!(0)),
            ("id", json!(-1)),
            ("id", json!("42")),
            ("id", json!(1.5)),
            ("digest", Value::Null),
            ("digest", json!("sha256:abcd")),
            ("digest", json!(format!("sha256:{}", "g".repeat(64)))),
            ("digest", json!(format!("sha512:{}", "a".repeat(64)))),
        ] {
            let mut release = valid.clone();
            release["assets"][1][key] = value;
            assert!(
                parse_release(&serde_json::to_vec(&release).unwrap(), "target").is_err(),
                "{release}"
            );
        }
        let mut duplicate = valid;
        duplicate["assets"][0]["name"] = json!("target");
        duplicate["assets"][0]["digest"] = duplicate["assets"][1]["digest"].clone();
        assert!(parse_release(&serde_json::to_vec(&duplicate).unwrap(), "target").is_err());
        assert!(parse_release(b"{", "target").is_err());
    }

    #[test]
    fn unsafe_zip() {
        let target = linux_x64();
        let expected = "bun-linux-x64/bun";

        // checksum mismatch
        let tmp = tempfile::tempdir().unwrap();
        let sentinel = tmp.path().join("executed");
        let script = fake_script(&sentinel);
        let archive = make_zip(&[Item::File(expected, &script, 0o755)]);
        let cache = tmp.path().join("cache");
        let err = synthetic_fetch(&target, &cache, &archive, Some("0".repeat(64))).unwrap_err();
        assert!(err.to_string().contains("checksum mismatch"), "{err}");
        assert!(
            !sentinel.exists(),
            "executed archive after checksum mismatch"
        );
        assert!(!cache.join("bun").exists());

        // wrong architecture
        let tmp = tempfile::tempdir().unwrap();
        let sentinel = tmp.path().join("executed");
        let script = fake_script(&sentinel);
        let archive = make_zip(&[Item::File("bun-linux-aarch64/bun", &script, 0o755)]);
        let cache = tmp.path().join("cache");
        let err = synthetic_fetch(&target, &cache, &archive, None).unwrap_err();
        assert!(err.to_string().contains("expected executable"), "{err}");
        assert!(!sentinel.exists(), "executed wrong-architecture archive");
        assert!(!cache.join("bun").exists());

        // traversal
        let tmp = tempfile::tempdir().unwrap();
        let sentinel = tmp.path().join("executed");
        let script = fake_script(&sentinel);
        let archive = make_zip(&[
            Item::File(expected, &script, 0o755),
            Item::File("../escaped", b"bad", 0o644),
        ]);
        let cache = tmp.path().join("cache");
        let err = synthetic_fetch(&target, &cache, &archive, None).unwrap_err();
        assert!(err.to_string().contains("unsafe archive path"), "{err}");
        assert!(!sentinel.exists(), "executed archive with traversal entry");
        assert!(!tmp.path().join("escaped").exists());

        // absolute
        let tmp = tempfile::tempdir().unwrap();
        let sentinel = tmp.path().join("executed");
        let script = fake_script(&sentinel);
        let archive = make_zip(&[
            Item::File(expected, &script, 0o755),
            Item::File("/tmp/pi-aot-absolute", b"bad", 0o644),
        ]);
        let cache = tmp.path().join("cache");
        let err = synthetic_fetch(&target, &cache, &archive, None).unwrap_err();
        assert!(err.to_string().contains("unsafe archive path"), "{err}");
        assert!(!sentinel.exists(), "executed archive with absolute entry");

        // link entry
        let tmp = tempfile::tempdir().unwrap();
        let sentinel = tmp.path().join("executed");
        let script = fake_script(&sentinel);
        let archive = make_zip(&[
            Item::File(expected, &script, 0o755),
            Item::Link("bun-linux-x64/link", "/etc/passwd"),
        ]);
        let cache = tmp.path().join("cache");
        let err = synthetic_fetch(&target, &cache, &archive, None).unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        assert!(!sentinel.exists(), "executed archive with link entry");
    }

    #[test]
    fn cached_recheck() {
        let target = linux_x64();
        let tmp = tempfile::tempdir().unwrap();
        let sentinel = tmp.path().join("executed");
        let script = fake_script(&sentinel);
        let archive = make_zip(&[Item::File("bun-linux-x64/bun", &script, 0o755)]);
        let cache = tmp.path().join("cache");

        let first = synthetic_fetch(&target, &cache, &archive, None).unwrap();
        assert_eq!(first.revision, REVISION);
        assert_eq!(first.digest, sha256_hex(&script));
        assert_ne!(first.digest, sha256_hex(&archive));
        assert!(first.path.is_file());
        assert!(first.path.starts_with(cache.join(&first.digest)));

        let metadata = std::fs::read_to_string(cache.join("metadata.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&metadata).unwrap();
        assert_eq!(value["archiveDigest"], sha256_hex(&archive));
        assert_eq!(value["executableDigest"], sha256_hex(&script));

        let spec = asset_spec(&target).unwrap();
        let release = release_json(&spec.asset, &sha256_hex(&archive));
        let archive_url = format!("{ASSET_PREFIX}42");
        let archive_calls = Cell::new(0);
        let download = |url: &str, _limit: u64| -> Result<Vec<u8>> {
            if url == RELEASE_URL {
                Ok(release.clone())
            } else if url == archive_url.as_str() {
                archive_calls.set(archive_calls.get() + 1);
                Err(Error::new("test", "cache hit requested archive"))
            } else {
                Err(Error::new("test", format!("unexpected URL {url}")))
            }
        };
        let second = fetch_with(&target, &cache, &download).unwrap();
        assert_eq!(second.revision, REVISION);
        assert_eq!(second.digest, first.digest);
        assert_eq!(archive_calls.get(), 0);

        std::fs::write(&second.path, b"tampered").unwrap();
        let archive_calls = Cell::new(0);
        let download = |url: &str, limit: u64| -> Result<Vec<u8>> {
            let bytes = if url == RELEASE_URL {
                release.clone()
            } else if url == archive_url.as_str() {
                archive_calls.set(archive_calls.get() + 1);
                archive.clone()
            } else {
                return Err(Error::new("test", format!("unexpected URL {url}")));
            };
            if bytes.len() as u64 > limit {
                return Err(Error::new("fetch", "synthetic download exceeds bound"));
            }
            Ok(bytes)
        };
        let third = fetch_with(&target, &cache, &download).unwrap();
        assert_eq!(archive_calls.get(), 1);
        assert_eq!(third.digest, sha256_hex(&script));
        assert_eq!(std::fs::read(&third.path).unwrap(), script);
    }

    #[test]
    fn revision_and_capabilities() {
        let target = linux_x64();
        let expected = "bun-linux-x64/bun";

        let tmp = tempfile::tempdir().unwrap();
        let sentinel = tmp.path().join("executed");
        let script = fake_script_with(&sentinel, "1.5.1-debug.1", FLAGS);
        let archive = make_zip(&[Item::File(expected, &script, 0o755)]);
        let cache = tmp.path().join("cache");
        let err = synthetic_fetch(&target, &cache, &archive, None).unwrap_err();
        assert!(err.to_string().contains("canary"), "{err}");
        assert!(!cache.join("bun").exists());

        let tmp = tempfile::tempdir().unwrap();
        let sentinel = tmp.path().join("executed");
        let script = fake_script_with(&sentinel, REVISION, "--compile --aot");
        let archive = make_zip(&[Item::File(expected, &script, 0o755)]);
        let cache = tmp.path().join("cache");
        let err = synthetic_fetch(&target, &cache, &archive, None).unwrap_err();
        assert!(err.to_string().contains("capabilit"), "{err}");
        assert!(!cache.join("bun").exists());
    }
}
