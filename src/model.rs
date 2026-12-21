use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub phase: String,
    pub entry_id: Option<String>,
    pub cause: String,
}

impl Error {
    pub fn new(phase: impl Into<String>, cause: impl Into<String>) -> Self {
        Self {
            phase: phase.into(),
            entry_id: None,
            cause: cause.into(),
        }
    }

    pub fn for_entry(
        phase: impl Into<String>,
        entry_id: impl Into<String>,
        cause: impl Into<String>,
    ) -> Self {
        Self {
            phase: phase.into(),
            entry_id: Some(entry_id.into()),
            cause: cause.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.entry_id {
            Some(id) => write!(f, "{} (entry {}): {}", self.phase, id, self.cause),
            None => write!(f, "{}: {}", self.phase, self.cause),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Env {
    pub argv0: OsString,
    pub cwd: PathBuf,
    pub path: OsString,
    pub home: Option<PathBuf>,
    pub agent_override: Option<PathBuf>,
    pub state_root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upstream {
    pub install_root: PathBuf,
    pub executable: PathBuf,
    pub package_root: Option<PathBuf>,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub agent_dir: PathBuf,
    pub upstream: Upstream,
    pub state_root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub os: String,
    pub arch: String,
    pub abi: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compiler {
    pub path: PathBuf,
    pub revision: String,
    pub digest: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Exit(i32),
    Signal(i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Command {
    Setup,
    Status,
    Rebuild,
    Rollback,
    UpdateBun,
    ShimInstall,
    ShimUninstall,
    Uninstall,
    Daily,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OfficialScope {
    SelfOnly,
    Extensions,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Route {
    Manage(Command),
    Launch,
    Official(Option<OfficialScope>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    Setup,
    Rebuild,
    Launch,
    Mutation,
    Daily,
    UpdateBun,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PermitScope {
    Fixture,
    Approved(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permit {
    pub profile: String,
    pub graph_digest: String,
    pub probe_key: String,
    pub scope: PermitScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    Verified,
    Attributed(Vec<String>),
    Unverified(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Publish,
    RetryOnce(Vec<String>),
    Official,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMetadata {
    pub size: u64,
    pub modified_ns: Option<u64>,
    pub identity: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedPath {
    pub path: PathBuf,
    pub metadata: Option<FileMetadata>,
    pub content_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub profile: Profile,
    pub target: Target,
    pub compiler: Compiler,
    pub pi_digest: String,
    pub adapter_version: String,
    pub config_digest: String,
    pub entries: Vec<Entry>,
    pub watched_paths: Vec<WatchedPath>,
    pub install_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keys {
    pub bundle_keys: BTreeMap<String, String>,
    pub exclusions: BTreeMap<String, String>,
    pub native: String,
    pub probe: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationRecord {
    pub trusted_smoke: bool,
    pub permit: Option<Permit>,
    pub verdict: Option<Verdict>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub profile: Profile,
    pub stage: PathBuf,
    pub executable: PathBuf,
    pub snapshot: Snapshot,
    pub keys: Keys,
    pub validation: ValidationRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Generation {
    pub id: String,
    pub candidate: Candidate,
    pub checksums: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    Pending,
    Official,
    Approved(Permit),
    Active(Box<Generation>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Inspect,
    Prepare,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub schema: u32,
    pub op: Op,
    pub profile_id: String,
    pub agent_dir: PathBuf,
    pub package_root: PathBuf,
    pub stage_dir: PathBuf,
    pub bundle_dir: PathBuf,
    pub bun_path: PathBuf,
    pub entries: Vec<Entry>,
    pub bundle_keys: BTreeMap<String, String>,
    pub excluded: Vec<String>,
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub origin: String,
    pub source: PathBuf,
    pub enabled: bool,
    pub dependencies: Vec<PathBuf>,
    pub assets: Vec<PathBuf>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub bundle: Option<PathBuf>,
    pub chunks: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Failure {
    #[serde(deserialize_with = "Option::deserialize")]
    pub entry_id: Option<String>,
    pub phase: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reply {
    pub schema: u32,
    pub entries: Vec<Entry>,
    pub watch_paths: Vec<PathBuf>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub cli: Option<PathBuf>,
    pub workers: Vec<PathBuf>,
    pub assets: Vec<PathBuf>,
    pub failures: Vec<Failure>,
}

fn require_schema(schema: u32, phase: &str) -> Result<()> {
    if schema != SCHEMA_VERSION {
        return Err(Error::new(
            phase,
            format!("unsupported schema {schema}; expected {SCHEMA_VERSION}"),
        ));
    }
    Ok(())
}

fn require_nonempty(value: &str, field: &str, phase: &str) -> Result<()> {
    if value.is_empty() {
        return Err(Error::new(phase, format!("{field} must not be empty")));
    }
    Ok(())
}

fn require_absolute(path: &Path, field: &str, phase: &str) -> Result<()> {
    if !path.is_absolute() {
        return Err(Error::new(
            phase,
            format!("{field} must be an absolute path"),
        ));
    }
    Ok(())
}

impl Entry {
    pub fn validate(&self, phase: &str) -> Result<()> {
        if self.id.is_empty() {
            return Err(Error::new(phase, "entry id must not be empty"));
        }
        if self.origin.is_empty() {
            return Err(Error::for_entry(
                phase,
                &self.id,
                "entry origin must not be empty",
            ));
        }
        if !self.source.is_absolute() {
            return Err(Error::for_entry(
                phase,
                &self.id,
                "entry source must be an absolute path",
            ));
        }
        for (i, path) in self.dependencies.iter().enumerate() {
            if !path.is_absolute() {
                return Err(Error::for_entry(
                    phase,
                    &self.id,
                    format!("entry dependency {i} must be an absolute path"),
                ));
            }
        }
        for (i, path) in self.assets.iter().enumerate() {
            if !path.is_absolute() {
                return Err(Error::for_entry(
                    phase,
                    &self.id,
                    format!("entry asset {i} must be an absolute path"),
                ));
            }
        }
        if let Some(bundle) = &self.bundle {
            if !bundle.is_absolute() {
                return Err(Error::for_entry(
                    phase,
                    &self.id,
                    "entry bundle must be an absolute path",
                ));
            }
        }
        for (i, chunk) in self.chunks.iter().enumerate() {
            if !chunk.is_absolute() {
                return Err(Error::for_entry(
                    phase,
                    &self.id,
                    format!("entry chunk {i} must be an absolute path"),
                ));
            }
        }
        Ok(())
    }
}

impl Request {
    pub fn validate(&self) -> Result<()> {
        require_schema(self.schema, "request")?;
        require_nonempty(&self.profile_id, "profileId", "request")?;
        require_absolute(&self.agent_dir, "agentDir", "request")?;
        require_absolute(&self.package_root, "packageRoot", "request")?;
        require_absolute(&self.stage_dir, "stageDir", "request")?;
        require_absolute(&self.bundle_dir, "bundleDir", "request")?;
        require_absolute(&self.bun_path, "bunPath", "request")?;

        let mut ids = BTreeSet::new();
        for entry in &self.entries {
            if !ids.insert(entry.id.as_str()) {
                return Err(Error::new(
                    "request",
                    format!("duplicate entry id {}", entry.id),
                ));
            }
            entry.validate("request")?;
        }
        for (key, value) in &self.bundle_keys {
            if key.is_empty() || value.is_empty() {
                return Err(Error::new(
                    "request",
                    "bundleKeys must not contain empty keys or values",
                ));
            }
        }
        for id in &self.excluded {
            require_nonempty(id, "excluded entry id", "request")?;
        }
        Ok(())
    }
}

impl Failure {
    pub fn validate(&self, phase: &str) -> Result<()> {
        if let Some(id) = &self.entry_id {
            if id.is_empty() {
                return Err(Error::new(phase, "failure entryId must not be empty"));
            }
        }
        require_nonempty(&self.phase, "failure phase", phase)?;
        require_nonempty(&self.reason, "failure reason", phase)?;
        Ok(())
    }
}

impl Reply {
    pub fn validate(&self) -> Result<()> {
        require_schema(self.schema, "reply")?;
        let mut ids = BTreeSet::new();
        for entry in &self.entries {
            if !ids.insert(entry.id.as_str()) {
                return Err(Error::new(
                    "reply",
                    format!("duplicate entry id {}", entry.id),
                ));
            }
            entry.validate("reply")?;
        }
        for (i, path) in self.watch_paths.iter().enumerate() {
            require_absolute(path, &format!("watchPaths[{i}]"), "reply")?;
        }
        if let Some(cli) = &self.cli {
            require_absolute(cli, "cli", "reply")?;
        }
        for (i, worker) in self.workers.iter().enumerate() {
            require_absolute(worker, &format!("workers[{i}]"), "reply")?;
        }
        for (i, asset) in self.assets.iter().enumerate() {
            require_absolute(asset, &format!("assets[{i}]"), "reply")?;
        }
        for failure in &self.failures {
            failure.validate("reply")?;
        }
        Ok(())
    }
}

pub fn decode(bytes: &[u8]) -> Result<Request> {
    let request: Request = serde_json::from_slice(bytes)
        .map_err(|err| Error::new("request", format!("invalid request JSON: {err}")))?;
    request.validate()?;
    Ok(request)
}

pub fn decode_reply(bytes: &[u8]) -> Result<Reply> {
    let reply: Reply = serde_json::from_slice(bytes)
        .map_err(|err| Error::new("reply", format!("invalid reply JSON: {err}")))?;
    reply.validate()?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const CORPUS: &str = include_str!("../contracts/v1.json");

    fn corpus() -> Value {
        serde_json::from_str(CORPUS).expect("corpus is valid JSON")
    }

    #[test]
    fn reject_v2() {
        let good = corpus();
        assert!(decode(good["request"].to_string().as_bytes()).is_ok());
        assert!(decode_reply(good["reply"].to_string().as_bytes()).is_ok());

        let mut request = good["request"].clone();
        request["schema"] = json!(2);
        let err = decode(request.to_string().as_bytes()).unwrap_err();
        assert!(err.to_string().contains("schema 2"));

        let mut reply = good["reply"].clone();
        reply["schema"] = json!(2);
        let err = decode_reply(reply.to_string().as_bytes()).unwrap_err();
        assert!(err.to_string().contains("schema 2"));
    }

    #[test]
    fn corpus_roundtrip() {
        let value = corpus();
        let request_json = value["request"].to_string();
        let request = decode(request_json.as_bytes()).unwrap();
        assert_eq!(request.schema, 1);
        assert_eq!(request.op, Op::Inspect);
        assert_eq!(request.profile_id, "demo");
        assert_eq!(request.agent_dir, PathBuf::from("/tmp/Pi α"));
        assert_eq!(request.entries.len(), 1);
        assert_eq!(request.entries[0].source, PathBuf::from("/tmp/Pi α/x.ts"));
        assert_eq!(
            request.entries[0].dependencies,
            vec![PathBuf::from("/tmp/lib.js")]
        );
        assert!(request.entries[0].bundle.is_none());
        assert_eq!(
            request.bundle_keys.get("x").map(String::as_str),
            Some("key")
        );
        assert!(!request.force);
        assert_eq!(serde_json::to_value(&request).unwrap(), value["request"]);

        let reply_json = value["reply"].to_string();
        let reply = decode_reply(reply_json.as_bytes()).unwrap();
        assert_eq!(reply.schema, 1);
        assert!(reply.entries.is_empty());
        assert!(reply.watch_paths.is_empty());
        assert!(reply.cli.is_none());
        assert!(reply.workers.is_empty());
        assert!(reply.assets.is_empty());
        assert!(reply.failures.is_empty());
        assert_eq!(serde_json::to_value(&reply).unwrap(), value["reply"]);

        let request_string = serde_json::to_string(&request).unwrap();
        assert_eq!(decode(request_string.as_bytes()).unwrap(), request);

        let reply_string = serde_json::to_string(&reply).unwrap();
        assert_eq!(decode_reply(reply_string.as_bytes()).unwrap(), reply);
    }

    #[test]
    fn invalid_cases() {
        let value = corpus();
        let good_request = value["request"].clone();
        let good_reply = value["reply"].clone();

        let mut bad = good_request.clone();
        bad["op"] = json!("probe");
        assert!(decode(bad.to_string().as_bytes()).is_err());

        let mut bad = good_request.clone();
        bad["agentDir"] = json!("relative/agent");
        assert!(decode(bad.to_string().as_bytes()).is_err());

        let mut bad = good_request.clone();
        bad["entries"][0]["source"] = json!("relative/x.ts");
        assert!(decode(bad.to_string().as_bytes()).is_err());

        let mut bad = good_request.clone();
        bad["entries"][0]["dependencies"] = json!(["relative/lib.js"]);
        assert!(decode(bad.to_string().as_bytes()).is_err());

        let mut bad = good_request.clone();
        bad["entries"][0]["origin"] = json!(7);
        assert!(decode(bad.to_string().as_bytes()).is_err());

        let mut bad = good_request.clone();
        bad["excluded"] = json!([7]);
        assert!(decode(bad.to_string().as_bytes()).is_err());

        let mut bad = good_request.clone();
        bad["bundleKeys"] = json!({"x": 7});
        assert!(decode(bad.to_string().as_bytes()).is_err());

        let mut bad = good_request.clone();
        bad["unexpected"] = json!(true);
        assert!(decode(bad.to_string().as_bytes()).is_err());

        let mut bad = good_request.clone();
        bad.as_object_mut().unwrap().remove("bunPath");
        assert!(decode(bad.to_string().as_bytes()).is_err());

        let mut bad = good_request.clone();
        bad["entries"][0]["id"] = json!("");
        assert!(decode(bad.to_string().as_bytes()).is_err());

        let mut bad = good_reply.clone();
        bad["cli"] = json!("relative/cli");
        assert!(decode_reply(bad.to_string().as_bytes()).is_err());

        let mut bad = good_reply.clone();
        bad["watchPaths"] = json!(["/tmp/watch", "relative/watch"]);
        assert!(decode_reply(bad.to_string().as_bytes()).is_err());

        let mut bad = good_reply.clone();
        bad["failures"] = json!([{"entryId": 5, "phase": "bundle", "reason": "boom"}]);
        assert!(decode_reply(bad.to_string().as_bytes()).is_err());

        let mut bad = good_reply.clone();
        bad["extra"] = json!(null);
        assert!(decode_reply(bad.to_string().as_bytes()).is_err());

        assert!(decode(b"{not json").is_err());
        assert!(decode_reply(b"[]").is_err());
        assert!(decode(format!("{good_request} trailing").as_bytes()).is_err());

        let mut missing = good_reply.clone();
        missing.as_object_mut().unwrap().remove("cli");
        assert!(decode_reply(missing.to_string().as_bytes()).is_err());

        let mut prepare_reply = good_reply.clone();
        prepare_reply["entries"] = json!([{
            "id": "x",
            "origin": "global",
            "source": "/tmp/Pi α/x.ts",
            "enabled": true,
            "dependencies": ["/tmp/lib.js"],
            "assets": ["/tmp/Pi α/asset.txt"],
            "bundle": "/tmp/bundles/x.js",
            "chunks": ["/tmp/bundles/x-chunk.js"]
        }]);
        prepare_reply["watchPaths"] = json!(["/tmp/Pi α/x.ts", "/tmp/lib.js"]);
        prepare_reply["cli"] = json!("/tmp/stage/dist/bun/cli.js");
        prepare_reply["workers"] = json!(["/tmp/stage/src/image-resize-worker.ts"]);
        prepare_reply["assets"] = json!(["/tmp/stage/assets/theme.json"]);
        prepare_reply["failures"] = json!([
            {"entryId": null, "phase": "inspect", "reason": "none"},
            {"entryId": "x", "phase": "bundle", "reason": "warning"}
        ]);
        let text = prepare_reply.to_string();
        let parsed = decode_reply(text.as_bytes()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), prepare_reply);
    }
}
