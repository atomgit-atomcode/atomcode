//! Reverse policy declarations and execution grants share one process generation.
use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{ensure, Result};
use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{HostServices, NativeGrants};
use crate::plugin::dsh_trust::{remember_policy, RequiredPolicy};
use crate::ProductDirs;

pub struct PolicyHost {
    dirs: Arc<ProductDirs>,
    trusted: HashSet<String>,
    grants: Arc<NativeGrants>,
    native: AtomicBool,
    step_generation: AtomicU64,
    generation: AtomicU64,
    missing: Mutex<BTreeSet<RequiredPolicy>>,
}

impl PolicyHost {
    pub fn new(dirs: Arc<ProductDirs>, trusted: &[String], grants: Arc<NativeGrants>) -> Self {
        Self {
            dirs,
            trusted: trusted.iter().cloned().collect(),
            grants,
            native: false.into(),
            step_generation: 0.into(),
            generation: 0.into(),
            missing: Default::default(),
        }
    }

    pub fn expect(&self, missing: impl Iterator<Item = RequiredPolicy>) {
        let mut required = self.missing.lock().unwrap();
        for policy in missing {
            self.require_role(&policy);
            required.insert(policy);
        }
    }

    pub fn confirm_initial(&self, active: &BTreeSet<RequiredPolicy>) {
        self.missing.lock().unwrap().retain(|p| !active.contains(p));
    }

    pub fn ready(&self) -> bool {
        self.missing.lock().unwrap().is_empty()
    }

    pub fn missing_reason(&self) -> Option<String> {
        self.missing.lock().unwrap().iter().find(|p| p.role != "step").map(|p| format!(
            "required DSH policy unavailable: {} (row {}, role {}). Restore the approved package or explicitly revoke its trust.",
            p.package, p.row, p.role))
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn require_role(&self, policy: &RequiredPolicy) {
        if policy.role == "step" {
            self.step_generation.fetch_add(1, Ordering::AcqRel);
        } else {
            self.native.store(true, Ordering::Release);
        }
    }

    pub fn step_generation(&self) -> u64 {
        self.step_generation.load(Ordering::Acquire)
    }

    pub fn missing_step(&self) -> Option<String> {
        self.missing.lock().unwrap().iter().find(|p| p.role == "step")
            .map(|p| format!("Required DSH step policy unavailable: {} ({}). Restore the package or revoke its trust.", p.package, p.row))
    }

    pub fn requires_native(&self) -> bool {
        self.native.load(Ordering::Acquire)
    }
}

#[async_trait]
impl HostServices for PolicyHost {
    async fn invoke(
        &self,
        method: &str,
        params: Value,
        cancel: CancellationToken,
    ) -> Result<Value> {
        if method != "policy/require" {
            return self.grants.invoke(method, params, cancel).await;
        }
        ensure!(!cancel.is_cancelled(), "DSH policy declaration cancelled");
        let mut policy: RequiredPolicy = serde_json::from_value(params)?;
        // The legacy ledger used the wire label for listeners P1 never ran.
        if policy.role == "step-admission" {
            policy.role = "step".into();
        }
        ensure!(
            self.trusted.contains(&policy.package) && !policy.row.is_empty(),
            "unexpected DSH policy owner"
        );
        ensure!(
            matches!(policy.role.as_str(), "pre" | "execute" | "post" | "step"),
            "unknown DSH policy role"
        );
        // Fail closed immediately, including when durable publication fails.
        self.require_role(&policy);
        if policy.role != "step" {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
        let mut missing = self.missing.lock().unwrap();
        missing.insert(policy.clone());
        remember_policy(&self.dirs, &policy)?;
        missing.remove(&policy);
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::dsh_trust::required_policies;
    use serde_json::json;

    #[tokio::test]
    async fn a_required_step_does_not_create_a_native_tool_guard() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = Arc::new(ProductDirs::new(temp.path(), ".test"));
        let host = || PolicyHost::new(dirs.clone(), &["fixture".to_owned()], Arc::default());
        let current = host();
        current
            .invoke(
                "policy/require",
                json!({"package":"fixture","row":"admit","role":"step-admission"}),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(current.step_generation() > 0);
        assert!(!current.requires_native());
        assert_eq!(current.generation(), 0);

        let replacement = host();
        let required = required_policies(&dirs).unwrap();
        replacement.expect(required.iter().cloned());
        assert!(replacement.missing_step().unwrap().contains("fixture"));
        assert!(replacement.missing_reason().is_none());
        replacement.confirm_initial(&required);
        assert!(replacement.missing_step().is_none());
        assert!(!replacement.requires_native());
    }

    #[tokio::test]
    async fn cancelled_publication_and_lost_ack_have_distinct_recovery_states() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = Arc::new(ProductDirs::new(temp.path(), ".test"));
        let new_host = || PolicyHost::new(dirs.clone(), &["fixture".to_owned()], Arc::default());
        let params = json!({"package":"fixture","row":"guard","role":"pre"});
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(new_host()
            .invoke("policy/require", params.clone(), cancelled)
            .await
            .is_err());
        assert!(required_policies(&dirs).unwrap().is_empty());

        let host = new_host();
        host.invoke("policy/require", params.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert!(host.requires_native());
        drop(host);
        let required = required_policies(&dirs).unwrap();
        assert_eq!(required.len(), 1);
        let replacement = new_host();
        replacement.expect(required.into_iter());
        assert!(replacement.requires_native());
        assert!(!replacement.ready());
        replacement
            .invoke("policy/require", params, CancellationToken::new())
            .await
            .unwrap();
        assert!(replacement.ready());
        assert_eq!(required_policies(&dirs).unwrap().len(), 1);
    }
}
