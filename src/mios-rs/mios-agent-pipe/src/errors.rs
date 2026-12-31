// AI-hint: The error of a mios.toml value that is missing or malformed, naming its section and key and how to repair it.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/errors.py, src/mios-rs/mios-agent-pipe/src/kernel/config.rs
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MiosConfigError {
    pub message: String,
    pub section: String,
    pub key: String,
    pub help: String,
}

impl MiosConfigError {
    pub fn new(message: impl Into<String>, section: &str, key: &str, help: &str) -> Self {
        MiosConfigError {
            message: message.into(),
            section: section.into(),
            key: key.into(),
            help: help.into(),
        }
    }
}

impl fmt::Display for MiosConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "error: {}\n  --> mios.toml [{}]",
            self.message, self.section
        )?;
        if !self.key.is_empty() {
            write!(f, ".{}", self.key)?;
        }
        if !self.help.is_empty() {
            write!(f, "\n  help: {}", self.help)?;
        }
        Ok(())
    }
}

impl std::error::Error for MiosConfigError {}

impl From<MiosConfigError> for String {
    fn from(error: MiosConfigError) -> String {
        error.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_names_the_setting_and_its_repair() {
        for (key, help, shown) in [
            (
                "bg",
                "use #RRGGBB",
                "error: not a color\n  --> mios.toml [colors].bg\n  help: use #RRGGBB",
            ),
            ("bg", "", "error: not a color\n  --> mios.toml [colors].bg"),
            ("", "", "error: not a color\n  --> mios.toml [colors]"),
        ] {
            let error = MiosConfigError::new("not a color", "colors", key, help);
            assert_eq!(String::from(error), shown, "{key:?} {help:?}");
        }
    }
}
