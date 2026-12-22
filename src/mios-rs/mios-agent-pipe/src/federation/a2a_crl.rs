// AI-hint: Loads the revocation list file, checks caller keys against it and adds revoked ids to it.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_crl.py, usr/lib/mios/agent-pipe/mios_pipe/federation/a2a.py, src/mios-rs/mios-agent-pipe/src/identity/crl.rs
use crate::{
    app::{App, Part},
    dispatch::os_error,
    identity::{
        crl::{listed, Crl},
        principal::text_digest,
    },
    kernel::config,
    py,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::SystemTime,
};

/// The list last read and the file time it had; no time forces a new read.
type Cache = (Option<SystemTime>, Option<Arc<Crl>>);

/// a2a.py's `_CRL_PATH` and `_CRL_CACHE`.
pub struct CrlStore {
    path: PathBuf,
    /// Also held while the file is rewritten, so that no revocation overwrites another.
    cache: Mutex<Cache>,
}

impl Part for CrlStore {
    fn build(app: &App) -> Self {
        CrlStore {
            path: config::env_str(app, "MIOS_CRL_PATH", "/usr/share/mios/ai/v1/crl.json").into(),
            cache: Mutex::default(),
        }
    }
}

impl CrlStore {
    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// None when the file is missing or unreadable; an unchanged one is not read again.
    fn refresh(&self, cache: &mut Cache) -> Option<()> {
        let changed = std::fs::metadata(&self.path).ok()?.modified().ok()?;
        if cache.1.is_none() || cache.0 != Some(changed) {
            let document = read_document(&self.path)?;
            listed(&document)?;
            *cache = (Some(changed), Some(Arc::new(Crl::load(&document))));
        }
        Some(())
    }
}

fn read_document(path: &Path) -> Option<Value> {
    py::loads_ids(&std::fs::read_to_string(path).ok()?).ok()
}

/// The current list, read again when the file changed; without a readable file, the last one or an empty one.
pub fn load_crl(app: &Arc<App>) -> Arc<Crl> {
    let store = app.part::<CrlStore>();
    let mut cache = store.cache();
    let _unreadable_keeps_the_last = store.refresh(&mut cache);
    cache.1.clone().unwrap_or_default()
}

/// The id a caller key is revoked under, so that the list never holds the key itself.
fn crl_fingerprint(token: &str) -> String {
    format!("sha256:{}", text_digest(token))
}

/// Adds ids to the file and reloads it; returns how many were new, or why the file could not be written.
pub fn crl_persist_revoke(app: &Arc<App>, ids: &[String]) -> io::Result<usize> {
    let wanted = ids
        .iter()
        .map(|id| py::strip(id))
        .filter(|id| !id.is_empty());
    if wanted.clone().next().is_none() {
        return Ok(0);
    }
    let store = app.part::<CrlStore>();
    let mut cache = store.cache();
    // A missing or damaged file starts a new list.
    let existing = match read_document(&store.path) {
        Some(document) => listed(&document).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "its `revoked` is not a list")
        })?,
        None => Vec::new(),
    };
    let mut merged = unique(existing);
    let before = merged.len();
    merged.extend(wanted.map(str::to_owned));
    let merged = unique(merged);

    if let Some(parent) = store.path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut temporary = store.path.clone().into_os_string();
    temporary.push(".tmp");
    std::fs::write(&temporary, py::dumps(&json!({"revoked": merged}))).map_err(|why| {
        // Python's error text names the file.
        let place = py::repr_str(&temporary.to_string_lossy());
        io::Error::new(why.kind(), format!("{}: {place}", os_error(&why)))
    })?;
    std::fs::rename(&temporary, &store.path)?;
    // The file time can be too coarse to show this change.
    cache.0 = None;
    let _unreadable_keeps_the_last = store.refresh(&mut cache);
    Ok(merged.len() - before)
}

fn unique(ids: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    ids.into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

/// `entry` is the caller's record, whose id, kid, fingerprint and principal are checked too.
pub fn caller_key_revoked(app: &Arc<App>, token: &str, entry: Option<&Value>) -> bool {
    let crl = load_crl(app);
    if crl.is_empty() {
        return false;
    }
    let token = py::strip(token);
    (!token.is_empty() && crl.is_revoked(&crl_fingerprint(token)))
        || entry.is_some_and(|entry| {
            ["id", "kid", "fingerprint", "principal"]
                .iter()
                .any(|key| crl.is_revoked(&py::str_or_empty(&entry[*key])))
        })
}

/// The ids a revoke request names; a raw token becomes its fingerprint.
pub fn revoke_ids_from_body(body: &Value) -> Vec<String> {
    let named = |key: &str| {
        let text = py::strip(&py::str_or_empty(&body[key])).to_owned();
        (!text.is_empty()).then_some(text)
    };
    let mut ids: Vec<_> = named("token")
        .map(|token| crl_fingerprint(&token))
        .into_iter()
        .collect();
    ids.extend(
        ["id", "fingerprint", "kid", "principal"]
            .into_iter()
            .filter_map(named),
    );
    unique(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_at(path: &Path) -> Arc<App> {
        App::for_test("", &[("MIOS_CRL_PATH", path.to_str().unwrap())])
    }
    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn a_revoked_key_is_refused_at_once_and_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/crl.json");
        let app = app_at(&path);
        assert!(!caller_key_revoked(&app, "secret", None));
        let named =
            revoke_ids_from_body(&json!({"token": " secret ", "id": "peer-é", "kid": "peer-é"}));
        assert_eq!(
            named,
            [
                "sha256:2bb80d537b1da3e38bd30361aa855686bde0eacd7162fef6a25fe97bf527a25b",
                "peer-é"
            ]
        );
        assert_eq!(crl_persist_revoke(&app, &named).unwrap(), 2);
        assert_eq!(
            crl_persist_revoke(&app, &ids(&["peer-é", " x "])).unwrap(),
            1
        );
        assert_eq!(crl_persist_revoke(&app, &ids(&[" ", ""])).unwrap(), 0);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"revoked": ["sha256:2bb80d537b1da3e38bd30361aa855686bde0eacd7162fef6a25fe97bf527a25b", "peer-\u00e9", "x"]}"#
        );
        for app in [app, app_at(&path)] {
            assert!(caller_key_revoked(&app, "secret", None));
            assert!(caller_key_revoked(
                &app,
                "other",
                Some(&json!({"principal": "x"}))
            ));
            assert!(!caller_key_revoked(
                &app,
                "other",
                Some(&json!({"name": "x", "id": null}))
            ));
            assert_eq!(load_crl(&app).len(), 3);
        }
    }

    #[test]
    fn a_damaged_or_removed_file_keeps_the_last_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crl.json");
        std::fs::write(&path, r#"["a"]"#).unwrap();
        let app = app_at(&path);
        assert!(load_crl(&app).is_revoked("a"));
        for damaged in ["{", r#"{"revoked": 5}"#] {
            std::fs::write(&path, damaged).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH)
                .unwrap();
            assert!(load_crl(&app).is_revoked("a"), "{damaged}");
            assert!(load_crl(&app_at(&path)).is_empty());
        }
        assert!(crl_persist_revoke(&app, &ids(&["b"])).is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(load_crl(&app).is_revoked("a"));
        assert_eq!(crl_persist_revoke(&app, &ids(&["b"])).unwrap(), 1);
        assert!(load_crl(&app).is_revoked("b") && !load_crl(&app).is_revoked("a"));
        std::fs::write(&path, r#"{"revoked": ["c"], "made": NaN}"#).unwrap();
        assert!(load_crl(&app_at(&path)).is_revoked("c"));
    }

    #[test]
    fn an_unwritable_store_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), "").unwrap();
        std::fs::create_dir(dir.path().join("crl.json.tmp")).unwrap();
        let why = crl_persist_revoke(&app_at(&dir.path().join("crl.json")), &ids(&["a"]));
        let place = dir.path().join("crl.json.tmp");
        assert_eq!(
            why.unwrap_err().to_string(),
            format!("[Errno 21] Is a directory: '{}'", place.display())
        );
        let app = app_at(&dir.path().join("file/crl.json"));
        assert!(crl_persist_revoke(&app, &ids(&["a"])).is_err());
        assert!(load_crl(&app).is_empty());
        assert!(revoke_ids_from_body(&json!(["id"])).is_empty());
    }

    #[test]
    fn revocations_made_together_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        let app = app_at(&dir.path().join("crl.json"));
        std::thread::scope(|scope| {
            for n in 0..8 {
                let app = &app;
                scope.spawn(move || crl_persist_revoke(app, &[format!("id{n}")]).unwrap());
            }
        });
        assert_eq!(load_crl(&app).len(), 8);
    }
}
