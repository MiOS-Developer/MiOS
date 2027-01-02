// AI-hint: The server's process-wide state: the environment and configuration it started with, plus each module's own state.
// AI-related: src/mios-rs/mios-agent-pipe/src/ctx.rs, usr/lib/mios/agent-pipe/server.py
use std::{
    any::{Any, TypeId},
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

/// State one module keeps for the life of the server (its Python module globals).
/// It is built on first use, so no module needs to be registered or configured by another.
pub trait Part: Send + Sync + Sized + 'static {
    fn build(app: &App) -> Self;
}

type Slot = Arc<OnceLock<Arc<dyn Any + Send + Sync>>>;

pub type Env = HashMap<String, String>;

pub struct App {
    env: Env,
    /// A test's own configuration; None reads the layered mios.toml.
    toml: Option<serde_json::Value>,
    parts: Mutex<HashMap<TypeId, Slot>>,
}

/// The environment of this process, as far as it is text.
pub fn process_env() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
}

/// An empty MIOS_* variable counts as unset, as mios_pipe/__init__.py has it.
fn is_set((name, value): &(String, String)) -> bool {
    !(value.is_empty() && name.starts_with("MIOS_"))
}

impl App {
    /// The running server: the process environment and the merged configuration.
    pub fn from_process() -> Arc<App> {
        App::with_env(process_env().filter(is_set))
    }

    /// The layered mios.toml as exactly this environment places it.
    pub fn with_env(env: impl Iterator<Item = (String, String)>) -> Arc<App> {
        Arc::new(App {
            env: env.collect(),
            toml: None,
            parts: Mutex::default(),
        })
    }

    /// An isolated App for tests: exactly this configuration text and this environment.
    pub fn for_test(toml_text: &str, env: &[(&str, &str)]) -> Arc<App> {
        let table: toml::Value = toml::from_str(toml_text).unwrap_or_else(|e| panic!("{e}"));
        Arc::new(App {
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            toml: Some(crate::kernel::config::from_toml(&table)),
            parts: Mutex::default(),
        })
    }

    pub fn env(&self) -> &Env {
        &self.env
    }

    /// The configuration a test supplied, or None in the running server.
    pub fn test_toml(&self) -> Option<&serde_json::Value> {
        self.toml.as_ref()
    }

    /// This App's `T`, built the first time it is asked for. Different parts may use each other in
    /// `build` as long as they do not form a cycle.
    pub fn part<T: Part>(&self) -> Arc<T> {
        let slot = {
            let mut parts = self
                .parts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            parts.entry(TypeId::of::<T>()).or_default().clone()
        };
        let held = slot.get_or_init(|| Arc::new(T::build(self))).clone();
        match held.downcast::<T>() {
            Ok(part) => part,
            Err(_) => unreachable!("parts are keyed by their own type"),
        }
    }

    /// Put `value` in place before anything asks for `T`; false when it already exists.
    pub fn preset<T: Part>(&self, value: T) -> bool {
        let slot = {
            let mut parts = self
                .parts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            parts.entry(TypeId::of::<T>()).or_default().clone()
        };
        slot.set(Arc::new(value)).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Port(u16);
    impl Part for Port {
        fn build(app: &App) -> Self {
            Port(app.env()["PORT"].parse().unwrap())
        }
    }
    struct Url(String);
    impl Part for Url {
        fn build(app: &App) -> Self {
            Url(format!("http://h:{}", app.part::<Port>().0))
        }
    }

    #[test]
    fn parts_are_built_once_from_their_own_app() {
        let one = App::for_test("", &[("PORT", "1")]);
        let two = App::for_test("", &[("PORT", "2")]);
        assert_eq!(one.part::<Url>().0, "http://h:1");
        assert_eq!(two.part::<Url>().0, "http://h:2");
        assert!(Arc::ptr_eq(&one.part::<Port>(), &one.part::<Port>()));
        assert!(!one.preset(Port(3)));
    }

    #[test]
    fn an_empty_variable_of_mios_is_unset() {
        for (name, value, kept) in [
            ("MIOS_FIXTURE_FOO", "", false),
            ("MIOS_FIXTURE_BAR", "123", true),
            ("OTHER_VAR", "", true),
        ] {
            assert_eq!(is_set(&(name.into(), value.into())), kept, "{name}={value}");
        }
    }
}
