// AI-hint: Typed phase-failure diagnostic (miette) for the native build console; thiserror enum for its input errors.
// AI-related: src/mios-rs/mios-build/src/progress.rs, automation/build.sh
use miette::{Diagnostic, GraphicalReportHandler, GraphicalTheme};
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Rejected diagnostic input; gates match on the variant, not on text.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum DiagnosticError {
    #[error("phase name is empty or contains control characters")]
    BadPhase,
    #[error("step log path is empty or contains control characters")]
    BadLogPath,
}

/// A build phase that exited non-zero, naming the phase, exit code and step log.
#[derive(Debug, Error, Diagnostic)]
#[error("build phase {phase} failed with exit code {exit_code}")]
#[diagnostic(code(mios::build::phase_failed))]
pub struct PhaseFailure {
    pub phase: String,
    pub exit_code: i32,
    pub log: PathBuf,
    #[help]
    pub help: String,
}

fn clean(text: &str) -> bool {
    !text.trim().is_empty() && !text.chars().any(char::is_control)
}

impl PhaseFailure {
    pub fn new(phase: &str, exit_code: i32, log: &Path) -> Result<Self, DiagnosticError> {
        if !clean(phase) {
            return Err(DiagnosticError::BadPhase);
        }
        let shown = log.to_string_lossy();
        if !clean(&shown) {
            return Err(DiagnosticError::BadLogPath);
        }
        Ok(Self {
            phase: phase.to_owned(),
            exit_code,
            log: log.to_owned(),
            help: format!("read the step log for the cause: {shown}"),
        })
    }

    /// Plain-text (no ANSI) rendering, stable across terminals.
    pub fn render(&self) -> String {
        let mut out = String::new();
        let handler = GraphicalReportHandler::new_themed(GraphicalTheme::none());
        match handler.render_report(&mut out, self) {
            Ok(()) => out,
            Err(_) => format!("{self}\n{}\n", self.help),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_phase_code_and_log() {
        let d = PhaseFailure::new("20-services.sh", 7, Path::new("/tmp/s/stage-3.log")).unwrap();
        let r = d.render();
        assert!(r.contains("20-services.sh") && r.contains("exit code 7"));
        assert!(r.contains("/tmp/s/stage-3.log") && r.contains("mios::build::phase_failed"));
    }
    #[test]
    fn rejects_bad_input() {
        assert_eq!(
            PhaseFailure::new("", 1, Path::new("/x")).unwrap_err(),
            DiagnosticError::BadPhase
        );
        assert_eq!(
            PhaseFailure::new("a", 1, Path::new("")).unwrap_err(),
            DiagnosticError::BadLogPath
        );
    }
}
