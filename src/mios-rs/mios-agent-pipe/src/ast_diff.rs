// AI-hint: Compares two versions of a source file by structure, flags risky patterns, and holds the two-role review votes that allow a merge.
// AI-related: usr/lib/mios/agent-pipe/mios_ast_diff.py, tests/test-ast-diff-peer-review.sh
use std::sync::Mutex;

use serde_json::{Map, Value};

use crate::app::{App, Part};

/// `AstDiffEngine.compute_ast_diff`; the Python default `lang` is "python". Err when the code nests too deeply to compare.
pub fn compute_ast_diff(
    original_code: &str,
    modified_code: &str,
    lang: &str,
) -> Result<Value, String> {
    todo!("port")
}

/// `global_gate`: the open review records by review id.
#[derive(Default)]
pub struct TwoPeerReviewGate {
    reviews: Mutex<Map<String, Value>>,
}

impl Part for TwoPeerReviewGate {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

impl TwoPeerReviewGate {
    /// An empty `title` or `patch_id` gets a generated one. Returns the review record.
    pub fn create_review(
        &self,
        original_code: &str,
        modified_code: &str,
        lang: &str,
        title: &str,
        patch_id: Option<&str>,
    ) -> Result<Value, String> {
        todo!("port")
    }

    /// Err for an unknown review, role or decision; otherwise the updated record.
    pub fn submit_vote(
        &self,
        review_id: &str,
        role: &str,
        decision: &str,
        comment: &str,
    ) -> Result<Value, String> {
        todo!("port")
    }

    pub fn get_review(&self, review_id: &str) -> Result<Value, String> {
        todo!("port")
    }
}
