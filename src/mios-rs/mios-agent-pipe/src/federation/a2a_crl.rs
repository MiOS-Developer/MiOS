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
            path: config::env_str(app, "MIOS_CRL_PATH", "/var/lib/mios/agent-pipe/crl.json").into(),
            cache: Mutex::default(),
        }
    }
}

impl CrlStore {
    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads the file again when it changed. A missing one leaves the last list; so does a damaged one, which is logged
    /// once a change. Without any list nothing is revoked: a broken file must not block every caller.
    fn refresh(&self, cache: &mut Cache) -> Arc<Crl> {
        match self.read_changed(cache) {
            Ok(Some(ids)) => cache.1 = Some(Arc::new(Crl::new(&ids))),
            Ok(None) | Err(Damage::Missing) => {}
            Err(Damage::Text(why) | Damage::Place(_, why)) => {
                let effect = if cache.1.is_some() {
                    "revocations made since the last good copy do NOT apply"
                } else {
                    "NO revocation applies until it is repaired"
                };
                let path = self.path.display();
                crate::error!("revocation list {path} is damaged or unreadable ({why}): {effect}");
                cache.1.get_or_insert_default();
            }
        }
        cache.1.clone().unwrap_or_default()
    }

    /// The ids of a file that is not the one in the cache.
    fn read_changed(&self, cache: &mut Cache) -> Result<Option<Vec<String>>, Damage> {
        let changed = std::fs::metadata(&self.path).and_then(|file| file.modified());
        let changed = changed.map_err(|why| Damage::place(why, &self.path))?;
        if cache.1.is_some() && cache.0 == Some(changed) {
            return Ok(None);
        }
        cache.0 = Some(changed);
        self.ids().map(Some)
    }

    fn ids(&self) -> Result<Vec<String>, Damage> {
        let bytes = std::fs::read(&self.path).map_err(|why| Damage::place(why, &self.path))?;
        let document = py::utf8(&bytes).and_then(py::loads_ids);
        document
            .and_then(|document| listed(&document))
            .map_err(Damage::Text)
    }
}

/// Why the file gives no ids.
enum Damage {
    Missing,
    /// Not a list of ids.
    Text(String),
    /// It cannot be read.
    Place(io::ErrorKind, String),
}

impl Damage {
    fn place(why: io::Error, path: &Path) -> Damage {
        match why.kind() {
            io::ErrorKind::NotFound => Damage::Missing,
            kind => Damage::Place(kind, named(&why, &[path]).to_string()),
        }
    }
}

/// Python's error texts name the files.
fn named(why: &io::Error, places: &[&Path]) -> io::Error {
    let places = places.iter().map(|at| py::repr_str(&at.to_string_lossy()));
    let places = places.collect::<Vec<_>>().join(" -> ");
    io::Error::new(why.kind(), format!("{}: {places}", os_error(why)))
}

/// The list that applies now.
pub fn load_crl(app: &Arc<App>) -> Arc<Crl> {
    let store = app.part::<CrlStore>();
    let mut cache = store.cache();
    store.refresh(&mut cache)
}

/// The id a caller key is revoked under, so that the list never holds the key itself.
fn crl_fingerprint(token: &str) -> String {
    format!("sha256:{}", text_digest(token))
}

/// Adds ids to the file and reloads it; returns how many were new, or why the file could not be written. A damaged file is
/// kept as `.damaged`, and the ids in memory are written back.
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
    let existing = match store.ids() {
        Ok(ids) => ids,
        Err(Damage::Missing) => Vec::new(),
        Err(Damage::Place(kind, why)) => return Err(io::Error::new(kind, why)),
        Err(Damage::Text(why)) => {
            let mut aside = store.path.clone().into_os_string();
            aside.push(".damaged");
            let aside = Path::new(&aside);
            let path = store.path.display();
            crate::error!("revocation list {path} is damaged ({why}): kept as {path}.damaged");
            std::fs::rename(&store.path, aside)
                .map_err(|why| named(&why, &[&store.path, aside]))?;
            cache.1.as_ref().map_or_else(Vec::new, |crl| crl.ids())
        }
    };
    let mut merged = unique(existing);
    let before = merged.len();
    merged.extend(wanted.map(str::to_owned));
    let merged = unique(merged);

    if let Some(parent) = store.path.parent() {
        std::fs::create_dir_all(parent).map_err(|why| named(&why, &[parent]))?;
    }
    let mut temporary = store.path.clone().into_os_string();
    temporary.push(".tmp");
    let temporary = Path::new(&temporary);
    std::fs::write(temporary, py::dumps(&json!({"revoked": merged})))
        .map_err(|why| named(&why, &[temporary]))?;
    std::fs::rename(temporary, &store.path)
        .map_err(|why| named(&why, &[temporary, &store.path]))?;
    // The file time can be too coarse to show this change.
    cache.0 = None;
    store.refresh(&mut cache);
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

    const SECRET: &str = "sha256:2bb80d537b1da3e38bd30361aa855686bde0eacd7162fef6a25fe97bf527a25b";

    fn app_at(path: &Path) -> Arc<App> {
        App::for_test("", &[("MIOS_CRL_PATH", path.to_str().unwrap())])
    }

    fn revoke(app: &Arc<App>, ids: &[&str]) -> Result<usize, String> {
        let ids: Vec<_> = ids.iter().map(ToString::to_string).collect();
        crl_persist_revoke(app, &ids).map_err(|why| why.to_string())
    }

    #[test]
    fn revoked_keys_are_refused_at_once_after_a_restart_and_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/crl.json");
        let app = app_at(&path);
        assert!(!caller_key_revoked(&app, "secret", None), "no file yet");
        for (body, ids) in [
            (
                r#"{"token": " secret ", "id": "peer-é", "kid": "peer-é"}"#,
                vec![SECRET, "peer-é"],
            ),
            (r#"["id"]"#, vec![]),
        ] {
            let named = revoke_ids_from_body(&serde_json::from_str(body).unwrap());
            assert_eq!(named, ids, "{body}");
        }
        for (ids, new) in [
            ([SECRET, "peer-é"], 2),
            (["peer-é", " x "], 1),
            ([" ", ""], 0),
        ] {
            assert_eq!(revoke(&app, &ids), Ok(new), "{ids:?}");
        }
        let file = format!(r#"{{"revoked": ["{SECRET}", "peer-\u00e9", "x"]}}"#);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), file);
        for (label, app) in [("at once", app), ("after a restart", app_at(&path))] {
            for (token, entry, revoked) in [
                ("secret", json!(null), true),
                ("other", json!({"principal": "x"}), true),
                ("other", json!({"name": "x", "id": null}), false),
            ] {
                let got = caller_key_revoked(&app, token, Some(&entry));
                assert_eq!(got, revoked, "{label}: {token} {entry}");
            }
            assert!(caller_key_revoked(&app, "secret", None), "{label}");
            assert_eq!(load_crl(&app).len(), 3, "{label}");
        }

        let app = app_at(&dir.path().join("together.json"));
        std::thread::scope(|scope| {
            for n in 0..8 {
                let app = &app;
                scope.spawn(move || revoke(app, &[&format!("id{n}")]).unwrap());
            }
        });
        assert_eq!(load_crl(&app).len(), 8, "revoked together");
    }

    #[test]
    fn a_damaged_list_keeps_the_last_ids_and_an_unwritable_one_is_an_error() {
        let vendor = App::for_test("", &[]);
        let place = &vendor.part::<CrlStore>().path;
        assert_eq!(place, Path::new("/var/lib/mios/agent-pipe/crl.json"));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crl.json");
        // Each write has a file time of its own.
        let mut second = 0;
        let mut write = |text: &str| {
            std::fs::write(&path, text).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            second += 1;
            let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(second);
            file.set_modified(at).unwrap();
        };
        let aside = dir.path().join("crl.json.damaged");
        for damaged in [
            r#"{"revoked": ["go"#,
            r#"{"revoked": "gone"}"#,
            r#""gone""#,
            r#"{"revoked": null}"#,
        ] {
            write(r#"["gone", 7]"#);
            let app = app_at(&path);
            assert!(load_crl(&app).is_revoked("gone"));
            write(damaged);
            assert!(load_crl(&app).is_revoked("gone"), "{damaged}");
            let seen = app.part::<CrlStore>().cache().0;
            let now = std::fs::metadata(&path).unwrap().modified().unwrap();
            assert_eq!(seen, Some(now), "{damaged}: told once");
            let restarted = app_at(&path);
            assert!(load_crl(&restarted).is_empty(), "{damaged}: blocks nobody");
            assert!(!caller_key_revoked(&restarted, "gone", None));

            assert_eq!(revoke(&app, &["new"]), Ok(1), "{damaged}");
            let kept = std::fs::read_to_string(&path).unwrap();
            assert_eq!(kept, r#"{"revoked": ["7", "gone", "new"]}"#, "{damaged}");
            assert_eq!(std::fs::read_to_string(&aside).unwrap(), damaged);
            assert_eq!(load_crl(&app).ids(), ["7", "gone", "new"], "{damaged}");
        }
        let app = app_at(&path);
        assert_eq!(load_crl(&app).len(), 3);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(load_crl(&app).len(), 3, "removed");
        assert_eq!(revoke(&app, &["b"]), Ok(1));
        assert_eq!(load_crl(&app).ids(), ["b"], "a new list");
        std::fs::write(&path, r#"{"revoked": ["c"], "made": NaN}"#).unwrap();
        assert!(load_crl(&app_at(&path)).is_revoked("c"), "NaN beside it");

        std::fs::write(dir.path().join("file"), "").unwrap();
        std::fs::create_dir(dir.path().join("taken.tmp")).unwrap();
        std::fs::create_dir(dir.path().join("dir")).unwrap();
        std::fs::write(dir.path().join("stuck"), "{").unwrap();
        std::fs::create_dir(dir.path().join("stuck.damaged")).unwrap();
        for (name, error) in [
            ("taken", "[Errno 21] Is a directory: 'AT/taken.tmp'"),
            (
                "file/crl.json",
                "[Errno 20] Not a directory: 'AT/file/crl.json'",
            ),
            ("dir", "[Errno 21] Is a directory: 'AT/dir'"),
            (
                "stuck",
                "[Errno 21] Is a directory: 'AT/stuck' -> 'AT/stuck.damaged'",
            ),
        ] {
            let error = error.replace("AT", dir.path().to_str().unwrap());
            let app = app_at(&dir.path().join(name));
            assert_eq!(revoke(&app, &["a"]), Err(error), "{name}");
            assert!(load_crl(&app).is_empty(), "{name}");
        }
    }
}
