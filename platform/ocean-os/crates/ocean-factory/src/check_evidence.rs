//! Exact-commit, app-bound CI evidence. This does not authenticate the service
//! or establish that the push credential cannot impersonate the CI app.
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use serde_json::Value;

/// A trusted adapter must authenticate these read-only GitHub responses and
/// honor the exact repository, object ID, and suite ID supplied by the caller.
/// Both endpoints must request `per_page=100`; suite runs must request
/// `filter=all`. Adapters must propagate HTTP and decoding failures.
#[async_trait]
pub trait CheckEvidenceService: Send + Sync {
    async fn suites(&self, repo: &str, head: &str) -> Result<Value, String>;
    async fn runs(&self, repo: &str, suite_id: u64) -> Result<Value, String>;
}

/// Verify all classic required checks have an explicit trusted app binding,
/// and that the bounded, complete suite/run inventory on this exact commit
/// contains only successful matching runs for each required check.
///
/// This is one part of a merge gate, not credential-authority proof. The caller
/// must separately prove the actual push credential cannot impersonate any
/// configured check app or bypass protection. A live GitHub adapter is not wired.
pub async fn verify_exact_head_sources(
    service: &dyn CheckEvidenceService,
    repo: &str,
    head: &str,
    required: &Value,
) -> Result<BTreeMap<String, u64>, String> {
    if !super::valid_oid(head) || repo.is_empty() {
        return Err("invalid repository or head".into());
    }
    let checks = required
        .get("checks")
        .and_then(Value::as_array)
        .filter(|v| !v.is_empty())
        .ok_or("missing app-bound checks")?;
    let mut policy = BTreeMap::new();
    for check in checks {
        let name = check
            .get("context")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("invalid required check name")?;
        let app = check
            .get("app_id")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .ok_or("required check lacks app binding")?;
        if policy.insert(name.to_owned(), app).is_some() {
            return Err("duplicate required check name".into());
        }
    }
    let contexts = required
        .get("contexts")
        .and_then(Value::as_array)
        .ok_or("missing required contexts")?;
    for context in contexts {
        let name = context.as_str().ok_or("invalid required context")?;
        if !policy.contains_key(name) {
            return Err("unbound required context".into());
        }
    }

    let suites = service.suites(repo, head).await?;
    let suites = bounded_inventory(&suites, "check_suites")?;
    let mut suite_ids = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for suite in suites {
        let id = suite
            .get("id")
            .and_then(Value::as_u64)
            .filter(|id| *id > 0)
            .ok_or("invalid check suite id")?;
        if !suite_ids.insert(id) || suite.get("head_sha").and_then(Value::as_str) != Some(head) {
            return Err("duplicate suite or mismatched suite head".into());
        }
        let suite_app = suite
            .pointer("/app/id")
            .and_then(Value::as_u64)
            .filter(|id| *id > 0)
            .ok_or("missing suite app id")?;
        let response = service.runs(repo, id).await?;
        for run in bounded_inventory(&response, "check_runs")? {
            if run.get("head_sha").and_then(Value::as_str) != Some(head)
                || run.pointer("/app/id").and_then(Value::as_u64) != Some(suite_app)
                || run.pointer("/check_suite/id").and_then(Value::as_u64) != Some(id)
            {
                return Err("check run identity mismatch".into());
            }
            let name = run
                .get("name")
                .and_then(Value::as_str)
                .ok_or("invalid check run")?;
            if policy.get(name) == Some(&suite_app) {
                if suite.get("status").and_then(Value::as_str) != Some("completed")
                    || suite.get("conclusion").and_then(Value::as_str) != Some("success")
                    || run.get("status").and_then(Value::as_str) != Some("completed")
                    || run.get("conclusion").and_then(Value::as_str) != Some("success")
                {
                    return Err(format!("required check {name} is not successful"));
                }
                seen.insert(name.to_owned());
            }
        }
    }
    if seen.len() != policy.len() {
        return Err("required check source missing".into());
    }
    Ok(policy)
}

fn bounded_inventory<'a>(value: &'a Value, field: &str) -> Result<&'a [Value], String> {
    let entries = value
        .get(field)
        .and_then(Value::as_array)
        .ok_or("missing check inventory")?;
    let total = value
        .get("total_count")
        .and_then(Value::as_u64)
        .ok_or("missing check count")?;
    // One short page proves no hidden pagination only if the authenticated API
    // request explicitly asked for 100 entries. Exactly 100 is ambiguous.
    if entries.len() >= 100 || total != entries.len() as u64 {
        return Err("check inventory is truncated or oversized".into());
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    struct FakeService {
        suites: Value,
        runs: Value,
        observed: Mutex<Vec<String>>,
    }
    #[async_trait]
    impl CheckEvidenceService for FakeService {
        async fn suites(&self, repo: &str, head: &str) -> Result<Value, String> {
            self.observed.lock().unwrap().push(format!("{repo}:{head}"));
            Ok(self.suites.clone())
        }
        async fn runs(&self, repo: &str, suite_id: u64) -> Result<Value, String> {
            self.observed
                .lock()
                .unwrap()
                .push(format!("{repo}:suite:{suite_id}"));
            Ok(self.runs.clone())
        }
    }
    fn setup() -> (FakeService, Value, String) {
        let head = "a".repeat(40);
        let service = FakeService {
            suites: json!({"total_count":1,"check_suites":[{"id":10,"head_sha":head,"status":"completed","conclusion":"success","app":{"id":8}}]}),
            runs: json!({"total_count":1,"check_runs":[{"name":"build","head_sha":head,"status":"completed","conclusion":"success","app":{"id":8},"check_suite":{"id":10}}]}),
            observed: Mutex::new(vec![]),
        };
        (
            service,
            json!({"contexts":["build"],"checks":[{"context":"build","app_id":8}]}),
            head,
        )
    }
    #[tokio::test]
    async fn matches_app_bound_checks_to_exact_commit_and_suite() {
        let (service, policy, head) = setup();
        assert_eq!(
            verify_exact_head_sources(&service, "org/repo", &head, &policy)
                .await
                .unwrap(),
            BTreeMap::from([("build".to_owned(), 8)])
        );
        assert_eq!(
            *service.observed.lock().unwrap(),
            vec![format!("org/repo:{head}"), "org/repo:suite:10".into()]
        );
    }
    #[tokio::test]
    async fn rejects_wrong_head_app_failure_and_incomplete_inventory() {
        for case in 0..8 {
            let (mut service, mut policy, head) = setup();
            match case {
                0 => service.suites["check_suites"][0]["head_sha"] = json!("b".repeat(40)),
                1 => service.runs["check_runs"][0]["head_sha"] = json!("b".repeat(40)),
                2 => service.runs["check_runs"][0]["app"]["id"] = json!(9),
                3 => service.runs["check_runs"][0]["conclusion"] = json!("neutral"),
                4 => service.suites["total_count"] = json!(2),
                5 => policy["checks"][0]["app_id"] = Value::Null,
                6 => policy["contexts"] = json!(["build", "unbound"]),
                _ => service.suites["check_suites"][0]["status"] = json!("queued"),
            }
            assert!(
                verify_exact_head_sources(&service, "org/repo", &head, &policy)
                    .await
                    .is_err(),
                "case {case}"
            );
        }
    }
}
