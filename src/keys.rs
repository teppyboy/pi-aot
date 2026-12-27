use std::collections::HashMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::model::{Entry, Keys, Snapshot, WatchedPath};

const NATIVE_COMPILE_OPTIONS: &str = "bun build --compile --aot --no-compile-function-source --aot-allow-code-from-disk --no-compile-autoload-bunfig --no-compile-autoload-dotenv --compile-autoload-package-json";

pub fn keys(s: &Snapshot, embedded: &[Entry]) -> Keys {
    let w = Watched::new(s);
    let bundle_keys = s
        .entries
        .iter()
        .map(|entry| (entry.id.clone(), bundle_key(s, &w, entry)))
        .collect();
    let exclusions = s
        .entries
        .iter()
        .map(|entry| (entry.id.clone(), exclusion_key(s, &w, entry)))
        .collect();
    Keys {
        bundle_keys,
        exclusions,
        native: native_key(s, &w, embedded),
        probe: probe_key(s, &w, embedded),
    }
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(windows)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

#[cfg(not(any(unix, windows)))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

fn encode_fields(fields: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(fields.len() as u64).to_be_bytes());
    for field in fields {
        out.extend_from_slice(&(field.len() as u64).to_be_bytes());
        out.extend_from_slice(field);
    }
    out
}

fn digest(domain: &str, fields: &[Vec<u8>]) -> String {
    let mut payload = Vec::new();
    payload.extend_from_slice(&(domain.len() as u64).to_be_bytes());
    payload.extend_from_slice(domain.as_bytes());
    payload.extend_from_slice(&encode_fields(fields));
    let hash = Sha256::digest(&payload);
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn text(value: &str) -> Vec<u8> {
    value.as_bytes().to_vec()
}

fn number(value: u64) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

fn flag(value: bool) -> Vec<u8> {
    vec![u8::from(value)]
}

fn opt_text(value: Option<&str>) -> Vec<u8> {
    let mut out = vec![0];
    if let Some(value) = value {
        out[0] = 1;
        out.extend_from_slice(value.as_bytes());
    }
    out
}

fn opt_path(value: Option<&Path>) -> Vec<u8> {
    let mut out = vec![0];
    if let Some(value) = value {
        out[0] = 1;
        out.extend_from_slice(&path_bytes(value));
    }
    out
}

fn opt_number(value: Option<u64>) -> Vec<u8> {
    let mut out = vec![0];
    if let Some(value) = value {
        out[0] = 1;
        out.extend_from_slice(&value.to_be_bytes());
    }
    out
}

fn push_path_list(fields: &mut Vec<Vec<u8>>, paths: &[PathBuf]) {
    fields.push(number(paths.len() as u64));
    for path in paths {
        fields.push(path_bytes(path));
    }
}

fn push_profile(fields: &mut Vec<Vec<u8>>, s: &Snapshot) {
    fields.push(text(&s.profile.id));
    fields.push(path_bytes(&s.profile.agent_dir));
    fields.push(path_bytes(&s.profile.upstream.install_root));
    fields.push(path_bytes(&s.profile.upstream.executable));
    fields.push(opt_path(s.profile.upstream.package_root.as_deref()));
    fields.push(text(&s.profile.upstream.version));
    fields.push(path_bytes(&s.profile.state_root));
}

fn push_tool_env(fields: &mut Vec<Vec<u8>>, s: &Snapshot) {
    fields.push(text(&s.target.os));
    fields.push(text(&s.target.arch));
    fields.push(text(&s.target.abi));
    fields.push(text(&s.compiler.revision));
    fields.push(text(&s.compiler.digest));
    fields.push(text(&s.pi_digest));
    fields.push(text(&s.adapter_version));
}

fn push_entry(fields: &mut Vec<Vec<u8>>, entry: &Entry, include_outputs: bool) {
    fields.push(text(&entry.id));
    fields.push(text(&entry.origin));
    fields.push(path_bytes(&entry.source));
    fields.push(flag(entry.enabled));
    push_path_list(fields, &entry.dependencies);
    push_path_list(fields, &entry.assets);
    if include_outputs {
        fields.push(opt_path(entry.bundle.as_deref()));
        push_path_list(fields, &entry.chunks);
    }
}

fn watch_record(watch: &WatchedPath) -> Vec<u8> {
    let mut fields = Vec::new();
    fields.push(path_bytes(&watch.path));
    match &watch.metadata {
        Some(metadata) => {
            fields.push(flag(true));
            fields.push(number(metadata.size));
            fields.push(opt_number(metadata.modified_ns));
            fields.push(opt_text(metadata.identity.as_deref()));
        }
        None => fields.push(flag(false)),
    }
    fields.push(opt_text(watch.content_hash.as_deref()));
    encode_fields(&fields)
}

/// The watched records, encoded once. A profile has thousands, and every key needs some of them.
struct Watched<'a> {
    by_path: HashMap<&'a Path, Vec<Vec<u8>>>,
    upstream: Vec<Vec<u8>>,
}

impl<'a> Watched<'a> {
    fn new(s: &'a Snapshot) -> Self {
        let mut by_path: HashMap<&Path, Vec<Vec<u8>>> = HashMap::new();
        let mut upstream = Vec::new();
        for watch in &s.watched_paths {
            let record = watch_record(watch);
            if under_upstream(watch, s) {
                upstream.push(record.clone());
            }
            by_path.entry(&watch.path).or_default().push(record);
        }
        upstream.sort();
        upstream.dedup();
        Watched { by_path, upstream }
    }

    fn push_upstream(&self, fields: &mut Vec<Vec<u8>>) {
        fields.push(number(self.upstream.len() as u64));
        fields.extend_from_slice(&self.upstream);
    }

    fn push_closure(&self, fields: &mut Vec<Vec<u8>>, entry: &Entry, include_outputs: bool) {
        let outputs = entry.bundle.iter().chain(&entry.chunks);
        let mut records: Vec<_> = std::iter::once(&entry.source)
            .chain(&entry.dependencies)
            .chain(&entry.assets)
            .chain(outputs.filter(|_| include_outputs))
            .filter_map(|path| self.by_path.get(path.as_path()))
            .flatten()
            .collect();
        records.sort();
        records.dedup();
        fields.push(number(records.len() as u64));
        fields.extend(records.into_iter().cloned());
    }
}

fn under_upstream(watch: &WatchedPath, s: &Snapshot) -> bool {
    let path = &watch.path;
    path.starts_with(&s.profile.upstream.install_root)
        || path == &s.profile.upstream.executable
        || s.profile
            .upstream
            .package_root
            .as_ref()
            .is_some_and(|root| path.starts_with(root))
}

fn bundle_key(s: &Snapshot, w: &Watched, entry: &Entry) -> String {
    let mut fields = Vec::new();
    push_tool_env(&mut fields, s);
    push_entry(&mut fields, entry, true);
    w.push_closure(&mut fields, entry, true);
    w.push_upstream(&mut fields);
    digest("pi-aot/bundle/v1", &fields)
}

fn exclusion_key(s: &Snapshot, w: &Watched, entry: &Entry) -> String {
    let mut fields = Vec::new();
    push_tool_env(&mut fields, s);
    push_entry(&mut fields, entry, false);
    w.push_closure(&mut fields, entry, false);
    w.push_upstream(&mut fields);
    digest("pi-aot/exclusion/v1", &fields)
}

fn native_key(s: &Snapshot, w: &Watched, embedded: &[Entry]) -> String {
    let mut fields = Vec::new();
    push_profile(&mut fields, s);
    push_tool_env(&mut fields, s);
    fields.push(text(NATIVE_COMPILE_OPTIONS));
    w.push_upstream(&mut fields);
    fields.push(number(embedded.len() as u64));
    for (index, entry) in embedded.iter().enumerate() {
        fields.push(number(index as u64));
        push_entry(&mut fields, entry, true);
        fields.push(text(&bundle_key(s, w, entry)));
        w.push_closure(&mut fields, entry, true);
    }
    digest("pi-aot/native/v1", &fields)
}

fn probe_key(s: &Snapshot, w: &Watched, embedded: &[Entry]) -> String {
    let mut fields = Vec::new();
    push_profile(&mut fields, s);
    push_tool_env(&mut fields, s);
    fields.push(text(&s.config_digest));
    fields.push(text(NATIVE_COMPILE_OPTIONS));
    w.push_upstream(&mut fields);
    fields.push(number(s.entries.len() as u64));
    for entry in &s.entries {
        push_entry(&mut fields, entry, true);
        w.push_closure(&mut fields, entry, true);
    }
    fields.push(number(embedded.len() as u64));
    for entry in embedded {
        fields.push(text(&entry.id));
        fields.push(path_bytes(&entry.source));
        fields.push(text(&entry.origin));
    }
    digest("pi-aot/probe/v1", &fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Compiler, Entry, FileMetadata, Profile, Snapshot, Target, Upstream, WatchedPath,
    };
    use std::path::Path;

    fn digest_of(ch: char) -> String {
        std::iter::repeat_n(ch, 64).collect()
    }

    fn watch(path: &str, hash: &str, size: u64) -> WatchedPath {
        WatchedPath {
            path: path.into(),
            metadata: Some(FileMetadata {
                size,
                modified_ns: Some(size * 10),
                identity: Some(format!("id-{size}")),
            }),
            content_hash: Some(hash.into()),
        }
    }

    fn entry_a() -> Entry {
        Entry {
            id: "entry-a".into(),
            origin: "global".into(),
            source: "/synthetic/agent/extensions/a/index.ts".into(),
            enabled: true,
            dependencies: vec!["/synthetic/agent/extensions/shared/lib.ts".into()],
            assets: vec!["/synthetic/agent/extensions/a/theme.json".into()],
            bundle: Some("/synthetic/bundles/a/index.js".into()),
            chunks: vec!["/synthetic/bundles/a/chunk.js".into()],
        }
    }

    fn entry_b() -> Entry {
        Entry {
            id: "entry-b".into(),
            origin: "global".into(),
            source: "/synthetic/agent/extensions/b/index.ts".into(),
            enabled: true,
            dependencies: vec!["/synthetic/agent/extensions/shared/lib.ts".into()],
            assets: Vec::new(),
            bundle: None,
            chunks: Vec::new(),
        }
    }

    fn sample() -> Snapshot {
        Snapshot {
            profile: Profile {
                id: "profile-a".into(),
                agent_dir: "/synthetic/agent".into(),
                upstream: Upstream {
                    install_root: "/synthetic/pi".into(),
                    executable: "/synthetic/pi/bin/pi".into(),
                    package_root: Some("/synthetic/pi/package".into()),
                    version: "1.10.0".into(),
                },
                state_root: "/synthetic/state".into(),
            },
            target: Target {
                os: "linux".into(),
                arch: "x64".into(),
                abi: "gnu".into(),
            },
            compiler: Compiler {
                path: "/synthetic/bun".into(),
                revision: "1.5.1-canary.1+bf1961009".into(),
                digest: digest_of('a'),
            },
            pi_digest: digest_of('b'),
            adapter_version: "adapter-v1".into(),
            config_digest: "relevant-config-1".into(),
            entries: vec![entry_a(), entry_b()],
            watched_paths: vec![
                watch("/synthetic/agent/extensions/a/index.ts", "hash-a1", 11),
                watch("/synthetic/agent/extensions/a/theme.json", "hash-theme", 12),
                watch(
                    "/synthetic/agent/extensions/shared/lib.ts",
                    "hash-shared",
                    13,
                ),
                watch("/synthetic/agent/extensions/b/index.ts", "hash-b1", 14),
                watch("/synthetic/agent/settings.json", "ui-model-one", 15),
                watch("/synthetic/pi/package/package.json", "pi-package", 16),
            ],
            install_epoch: 7,
        }
    }

    #[test]
    fn scope() {
        let s = sample();
        let embedded = vec![s.entries[0].clone()];
        let base = keys(&s, &embedded);
        assert_eq!(base.native.len(), 64);
        assert_eq!(base.probe.len(), 64);
        assert_eq!(base.bundle_keys.len(), 2);
        assert_eq!(base.exclusions.len(), 2);

        let mut runtime_edit = s.clone();
        let runtime_source = runtime_edit
            .watched_paths
            .iter_mut()
            .find(|w| w.path == Path::new("/synthetic/agent/extensions/b/index.ts"))
            .unwrap();
        runtime_source.content_hash = Some("hash-b2".into());
        let edited = keys(&runtime_edit, &embedded);
        assert_ne!(edited.probe, base.probe, "runtime edit changes probe");
        assert_eq!(edited.native, base.native, "runtime edit leaves native key");
        assert_ne!(
            edited.bundle_keys["entry-b"], base.bundle_keys["entry-b"],
            "runtime edit changes its bundle key"
        );
        assert_eq!(
            edited.bundle_keys["entry-a"], base.bundle_keys["entry-a"],
            "runtime edit leaves embedded bundle key"
        );

        let mut graph_edit = s.clone();
        graph_edit.entries[1]
            .dependencies
            .push("/synthetic/agent/extensions/b/extra.ts".into());
        let graph = keys(&graph_edit, &embedded);
        assert_ne!(graph.probe, base.probe, "runtime graph edit changes probe");
        assert_eq!(
            graph.native, base.native,
            "runtime graph edit leaves native key"
        );

        let mut ui_edit = s.clone();
        let setting = ui_edit
            .watched_paths
            .iter_mut()
            .find(|w| w.path == Path::new("/synthetic/agent/settings.json"))
            .unwrap();
        setting.content_hash = Some("ui-model-two".into());
        setting.metadata = Some(FileMetadata {
            size: 17,
            modified_ns: Some(170),
            identity: Some("id-17".into()),
        });
        let ui = keys(&ui_edit, &embedded);
        assert_eq!(
            ui.native, base.native,
            "unrelated UI setting leaves native key"
        );
        assert_eq!(ui.probe, base.probe, "unrelated UI setting leaves probe");
    }

    #[test]
    fn closure_and_order() {
        let s = sample();
        let ordered = vec![s.entries[0].clone(), s.entries[1].clone()];
        let base = keys(&s, &ordered);

        let reversed = vec![s.entries[1].clone(), s.entries[0].clone()];
        assert_ne!(keys(&s, &reversed).native, base.native);

        let mut shared = s.clone();
        let dep = shared
            .watched_paths
            .iter_mut()
            .find(|w| w.path == Path::new("/synthetic/agent/extensions/shared/lib.ts"))
            .unwrap();
        dep.content_hash = Some("hash-shared-2".into());
        let shared_keys = keys(&shared, &ordered);
        for id in ["entry-a", "entry-b"] {
            assert_ne!(
                shared_keys.exclusions[id], base.exclusions[id],
                "shared dependency edit changes {id} exclusion key"
            );
        }
        assert_ne!(
            shared_keys.bundle_keys["entry-a"],
            base.bundle_keys["entry-a"]
        );
        assert_ne!(shared_keys.native, base.native);

        let mut config = s.clone();
        config.config_digest = "relevant-config-2".into();
        let config_keys = keys(&config, &ordered);
        assert_ne!(config_keys.probe, base.probe);
        assert_eq!(config_keys.native, base.native);

        let mut abi = s.clone();
        abi.target.abi = "musl".into();
        let abi_keys = keys(&abi, &ordered);
        assert_ne!(abi_keys.probe, base.probe);
        assert_ne!(abi_keys.native, base.native);
        assert_ne!(abi_keys.bundle_keys["entry-a"], base.bundle_keys["entry-a"]);
        assert_ne!(abi_keys.exclusions["entry-a"], base.exclusions["entry-a"]);

        let mut compiler = s.clone();
        compiler.compiler.digest = format!("{}c", &s.compiler.digest[..63]);
        let compiler_keys = keys(&compiler, &ordered);
        assert_ne!(compiler_keys.probe, base.probe);
        assert_ne!(compiler_keys.native, base.native);
        assert_ne!(
            compiler_keys.bundle_keys["entry-a"],
            base.bundle_keys["entry-a"]
        );
        assert_ne!(
            compiler_keys.exclusions["entry-a"],
            base.exclusions["entry-a"]
        );
    }

    #[test]
    fn length_delimited() {
        let mut left = sample();
        left.entries = vec![entry_a()];
        left.entries[0].id = "ab".into();
        left.entries[0].origin = "c".into();

        let mut right = left.clone();
        right.entries[0].id = "a".into();
        right.entries[0].origin = "bc".into();

        let left_keys = keys(&left, &left.entries);
        let right_keys = keys(&right, &right.entries);
        assert_ne!(
            left_keys.bundle_keys.values().next(),
            right_keys.bundle_keys.values().next()
        );
        assert_ne!(
            left_keys.exclusions.values().next(),
            right_keys.exclusions.values().next()
        );
        assert_ne!(left_keys.native, right_keys.native);
        assert_ne!(left_keys.probe, right_keys.probe);
    }

    /// Stored builds are found by these keys, so computing them differently would discard every build.
    #[test]
    fn keys_are_stable() {
        let mut s = sample();
        // Listed twice, as a file of both Pi and an extension is.
        s.watched_paths.push(s.watched_paths[0].clone());
        let k = keys(&s, &[entry_a()]);
        let all = format!(
            "{:?}{:?}{}{}",
            k.bundle_keys, k.exclusions, k.native, k.probe
        );
        // Paths are UTF-16 on Windows.
        let expected = if cfg!(windows) {
            "358a3b8aca26329e0582382586a69ec70b5072fa191fdce2193c8d96485e418a"
        } else {
            "82bddd2a409b7d1545c2037645f07953e4952550d5226da774233640e755be39"
        };
        assert_eq!(digest("test", &[text(&all)]), expected);
    }
}
