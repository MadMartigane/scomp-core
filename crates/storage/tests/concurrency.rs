use std::collections::HashMap;
use std::thread;

use scomp_storage::{
    AuditSettings, ClassifierSettings, ExecutionMode, GLOBAL_SECTOR, HarnessCapabilities,
    HarnessHealthCheck, HarnessInput, RouterConfigInput, RouterRuleInput, RouterStrategy, Store,
    StoreError,
};

const THREADS_PER_HANDLE: usize = 4;
const UNIQUE_KEYS_PER_THREAD: usize = 50;
const SHARED_UPSERTS_PER_THREAD: usize = 50;
const SHARED_KEY: &str = "shared";

#[test]
fn concurrent_writes_from_two_handles() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scomp.db");
    let handles = [Store::open(&path)?, Store::open(&path)?];

    let workers: Vec<_> = (0..THREADS_PER_HANDLE * handles.len())
        .map(|thread_index| {
            let store = handles[thread_index % handles.len()].clone();
            thread::spawn(move || -> Result<(), scomp_storage::StoreError> {
                for key_index in 0..UNIQUE_KEYS_PER_THREAD {
                    let key = format!("t{thread_index}-k{key_index}");
                    store.memory_set(GLOBAL_SECTOR, &key, "value")?;
                }
                for upsert in 0..SHARED_UPSERTS_PER_THREAD {
                    store.memory_set(
                        GLOBAL_SECTOR,
                        SHARED_KEY,
                        &format!("{thread_index}-{upsert}"),
                    )?;
                }
                Ok(())
            })
        })
        .collect();

    for worker in workers {
        worker.join().map_err(|_| "writer thread panicked")??;
    }

    let expected = THREADS_PER_HANDLE * handles.len() * UNIQUE_KEYS_PER_THREAD + 1;
    assert_eq!(handles[0].memory_list(GLOBAL_SECTOR, None)?.len(), expected);
    assert!(handles[1].memory_get(GLOBAL_SECTOR, SHARED_KEY)?.is_some());
    Ok(())
}

fn test_harness_input() -> HarnessInput {
    HarnessInput {
        command: "codex-acp".to_owned(),
        args: Vec::new(),
        env: Default::default(),
        model: None,
        enabled: true,
        workdir: None,
        turn_timeout_secs: None,
        turn_idle_timeout_secs: None,
        permission_default: None,
        capabilities: HarnessCapabilities::default(),
        health_check: HarnessHealthCheck::default(),
    }
}

#[test]
fn concurrent_router_mutations_preserve_referential_integrity()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("router.db");
    let handles = [Store::open(&path)?, Store::open(&path)?];

    for i in 0..8 {
        handles[0].harness_create(&format!("h-{i}"), &test_harness_input())?;
    }

    let writer_rule = handles[0].clone();
    let t_rules = thread::spawn(move || -> Result<(), StoreError> {
        for round in 0..40 {
            let target = format!("h-{}", round % 8);
            let fallback = format!("h-{}", (round + 1) % 8);
            let rule = RouterRuleInput {
                execution_mode: ExecutionMode::AcpRoute,
                position: round as i64,
                match_domains: vec!["code".to_owned()],
                match_keywords: vec![],
                match_mime_types: vec![],
                target_harness: Some(target),
                fallback_harnesses: vec![fallback],
                timeout_secs: None,
                permission_override: None,
            };
            match writer_rule.router_rule_create(&format!("rule-{round}"), &rule) {
                Ok(_) | Err(StoreError::InvalidInput(_)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    });

    let writer_cfg = handles[1].clone();
    let t_cfg = thread::spawn(move || -> Result<(), StoreError> {
        for round in 0..40 {
            let cfg = RouterConfigInput {
                strategy: RouterStrategy::DefaultOnly,
                default_harness: Some(format!("h-{}", round % 8)),
                allow_conversation_reroute: false,
                classifier: ClassifierSettings::default(),
                audit: AuditSettings::default(),
            };
            match writer_cfg.router_config_update(&cfg) {
                Ok(_) | Err(StoreError::InvalidInput(_)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    });

    let disabler = handles[0].clone();
    let t_disable = thread::spawn(move || -> Result<(), StoreError> {
        for round in 0..40 {
            let name = format!("h-{}", round % 8);
            match disabler.harness_set_enabled(&name, false) {
                Ok(_) | Err(StoreError::Conflict(_)) | Err(StoreError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    });

    let deleter = handles[1].clone();
    let t_delete = thread::spawn(move || -> Result<(), StoreError> {
        for round in 0..40 {
            let name = format!("h-{}", (round + 3) % 8);
            match deleter.harness_delete(&name) {
                Ok(()) | Err(StoreError::Conflict(_)) | Err(StoreError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    });

    for worker in [t_rules, t_cfg, t_disable, t_delete] {
        worker
            .join()
            .map_err(|_| "router worker thread panicked")??;
    }

    let harnesses: HashMap<String, bool> = handles[0]
        .harness_list()?
        .into_iter()
        .map(|h| (h.name, h.enabled))
        .collect();
    let config = handles[0].router_config_get()?;
    if let Some(default_harness) = config.default_harness {
        assert_eq!(harnesses.get(&default_harness).copied(), Some(true));
    }
    for rule in handles[0].router_rule_list()? {
        if let Some(target) = rule.target_harness {
            assert_eq!(rule.execution_mode, ExecutionMode::AcpRoute);
            assert_eq!(harnesses.get(&target).copied(), Some(true));
        } else {
            assert_eq!(rule.execution_mode, ExecutionMode::McpDirect);
        }
        for fallback in rule.fallback_harnesses {
            assert_eq!(harnesses.get(&fallback).copied(), Some(true));
        }
    }

    Ok(())
}
