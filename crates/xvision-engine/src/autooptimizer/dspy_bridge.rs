use async_trait::async_trait;

use crate::autooptimizer::pattern_snapshot::{Provenance, SnapshotDemo};

/// The structured result returned by every `DspyBridge::compile` call. Carries
/// the compiled instruction along with provenance (for cost tracking) and the
/// demo pool (for snapshot lineage).
#[derive(Debug, Clone)]
pub struct CompileResult {
    pub instruction: String,
    pub provenance: Provenance,
    pub demos: Vec<SnapshotDemo>,
    pub optimizer_name: String,
    pub rng_seed: u64,
}

impl CompileResult {
    pub fn empty(optimizer_name: impl Into<String>) -> Self {
        Self {
            instruction: String::new(),
            provenance: Provenance::default(),
            demos: vec![],
            optimizer_name: optimizer_name.into(),
            rng_seed: 0,
        }
    }
}

/// Offline DSPy compilation bridge. The engine never depends on xvision-dspy
/// directly; callers that wire up the flywheel supply a concrete implementation.
/// Tests and disabled paths use `NullDspyBridge`.
#[async_trait]
pub trait DspyBridge: Send + Sync {
    /// Compile a DSR (Demonstrate-Search-Retrieve) instruction from a cohort
    /// of observations. Each observation is an `(id, text)` pair where `id` is
    /// the `memory_items.id` used for snapshot lineage. Returns a `CompileResult`
    /// containing the compiled instruction, provenance, and scored demos.
    ///
    /// `base_instruction` is the current agent system prompt, used to warm-start
    /// the optimizer so it improves FROM the real prompt rather than generating
    /// from scratch. `None` when no base prompt is available.
    async fn compile(
        &self,
        namespace: &str,
        observations: &[(String, String)],
        base_instruction: Option<&str>,
    ) -> anyhow::Result<CompileResult>;
}

/// No-op bridge used when `dspy_enabled = false` or in tests that don't need
/// the compile path.
pub struct NullDspyBridge;
#[async_trait]
impl DspyBridge for NullDspyBridge {
    async fn compile(
        &self,
        _namespace: &str,
        _observations: &[(String, String)],
        _base_instruction: Option<&str>,
    ) -> anyhow::Result<CompileResult> {
        Ok(CompileResult::empty("null"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn null_bridge_returns_empty() {
        let bridge = NullDspyBridge;
        let result = bridge
            .compile("ns", &[("id1".to_string(), "text1".to_string())], None)
            .await
            .unwrap();
        assert!(result.instruction.is_empty());
        assert_eq!(result.optimizer_name, "null");
    }
}
