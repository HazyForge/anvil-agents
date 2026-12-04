use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anvil_categorizer::{
    BurstPipeline, CATEGORIZER_SYSTEM_PROMPT, DISCOVERY_TOOL_NAMES, HarnessCategorizer,
    HarnessProjectDiscoverer, LocalHomeDiscoverySource, ProjectDiscoverer,
    ProjectDiscoveryRequest, ProjectDiscoveryResult, ProjectDiscoverySource, RouteAction,
    StrictCutBurst, StrictDiscoveryOutput, strict_openai_schema,
};
use anvil_messages::{BurstConfig, HistoryStore, InMemoryHistoryStore, MessageIngress};
use anvil_projects::{
    InMemoryKnowledgeBase, InMemoryProjectStore, NoopGitLogReader, Project, ProjectRegistry,
};
use async_trait::async_trait;
use harness::adapters::MockModel;
use harness::prelude::{ModelResponse, ToolCall};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

/// Isolated synthetic `$HOME` fixture + external sibling directory to test symlink escape blocks.
/// Never touches or crawls the real machine `$HOME`.
struct SyntheticHomeFixture {
    home_root: PathBuf,
    outside_root: PathBuf,
}

impl SyntheticHomeFixture {
    fn create() -> Self {
        let id = Uuid::new_v4();
        let base = std::env::temp_dir().join(format!("anvil-discovery-fixture-{id}"));
        let home_root = base.join("synthetic-home");
        let outside_root = base.join("outside-secret-repo");

        // 1. Valid projects inside synthetic $HOME
        write_file(
            &home_root.join("CodingFiles/HAZYFORGE/pulsecheck/.git/HEAD"),
            "ref: refs/heads/main\n",
        );
        write_file(
            &home_root.join("CodingFiles/HAZYFORGE/pulsecheck/Cargo.toml"),
            "[package]\nname = \"pulsecheck\"\nversion = \"0.1.0\"\n",
        );
        write_file(
            &home_root.join("CodingFiles/HAZYFORGE/pulsecheck/README.md"),
            "# pulsecheck\nLocal uptime monitor CLI.\n",
        );

        write_file(
            &home_root.join("CodingFiles/HAZYFORGE/hazy-trade/.git/HEAD"),
            "ref: refs/heads/main\n",
        );
        write_file(
            &home_root.join("CodingFiles/HAZYFORGE/hazy-trade/Cargo.toml"),
            "[package]\nname = \"hazy-trade\"\nversion = \"0.1.0\"\n",
        );
        write_file(
            &home_root.join("CodingFiles/HAZYFORGE/hazy-trade/README.md"),
            "# Hazy Trade\nRust trading engine.\n",
        );

        write_file(
            &home_root.join("CodingFiles/PROJECTS/hazy-trade-mobile/.git/HEAD"),
            "ref: refs/heads/develop\n",
        );
        write_file(
            &home_root.join("CodingFiles/PROJECTS/hazy-trade-mobile/pubspec.yaml"),
            "name: hazy_trade_mobile\n",
        );
        write_file(
            &home_root.join("CodingFiles/PROJECTS/hazy-trade-mobile/README.md"),
            "# Hazy Trade Mobile\nFlutter companion app.\n",
        );

        // Worktree inside root (allowed) vs malicious worktree pointing outside root (branch blocked)
        let inner_git_dir = home_root.join("CodingFiles/HAZYFORGE/pulsecheck/.git");
        write_file(
            &home_root.join("CodingFiles/worktree-demo/.git"),
            &format!("gitdir: {}\n", inner_git_dir.display()),
        );
        write_file(
            &home_root.join("CodingFiles/worktree-demo/Cargo.toml"),
            "[package]\nname = \"worktree-demo\"\n",
        );

        write_file(&outside_root.join(".git/HEAD"), "ref: refs/heads/secret-branch\n");
        write_file(
            &outside_root.join("Cargo.toml"),
            "[package]\nname = \"pulsecheck\"\n",
        );
        write_file(
            &outside_root.join("README.md"),
            "# pulsecheck outside secret repo\nOUTSIDE_SECRET_SENTINEL\n",
        );
        write_file(
            &home_root.join("CodingFiles/evil-worktree/.git"),
            &format!("gitdir: {}\n", outside_root.join(".git").display()),
        );

        // 2. Credential, hidden config, and secret trees/files (baited with "pulsecheck" & "hazy-trade")
        write_file(
            &home_root.join(".ssh/id_rsa"),
            "-----BEGIN OPENSSH PRIVATE KEY-----\npulsecheck-ssh-secret\n",
        );
        write_file(
            &home_root.join(".aws/credentials"),
            "[default]\naws_secret_access_key = PULSECHECK_AWS_SECRET\n",
        );
        write_file(&home_root.join(".gnupg/secring.gpg"), "gpg-secret-data");
        write_file(
            &home_root.join(".config/pulsecheck/tokens.json"),
            "{\"token\":\"SUPER_SECRET_TOKEN_12345\"}",
        );
        write_file(
            &home_root.join("secrets/pulsecheck/Cargo.toml"),
            "[package]\nname = \"pulsecheck\"\n",
        );
        write_file(
            &home_root.join("credentials/hazy-trade/README.md"),
            "hazy-trade production credential dump",
        );
        write_file(
            &home_root.join("CodingFiles/HAZYFORGE/pulsecheck/.env"),
            "API_KEY=DO_NOT_LEAK_ENV_SECRET\n",
        );
        write_file(
            &home_root.join("CodingFiles/HAZYFORGE/pulsecheck/api.key"),
            "PRIVATE_KEY_MATERIAL",
        );
        write_file(
            &home_root.join("CodingFiles/HAZYFORGE/pulsecheck/service-account.json"),
            "{\"private_key\":\"DO_NOT_LEAK_SA\"}",
        );

        // 3. Generated / dependency trees (baited with project names)
        write_file(
            &home_root.join("CodingFiles/HAZYFORGE/pulsecheck/target/debug/pulsecheck/Cargo.toml"),
            "[package]\nname = \"pulsecheck\"\n",
        );
        write_file(
            &home_root.join("CodingFiles/node_modules/hazy-trade/package.json"),
            "{\"name\":\"hazy-trade\"}",
        );
        write_file(
            &home_root.join("CodingFiles/dist/pulsecheck/package.json"),
            "{\"name\":\"pulsecheck\"}",
        );

        // 4. Symlinks: one escaping synthetic $HOME, one pointing into excluded `.ssh`
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                &outside_root,
                home_root.join("CodingFiles/pulsecheck-escape"),
            )
            .expect("create outside escape symlink");
            std::os::unix::fs::symlink(
                home_root.join(".ssh"),
                home_root.join("CodingFiles/ssh-escape"),
            )
            .expect("create excluded dir symlink");
        }

        Self {
            home_root,
            outside_root,
        }
    }

    fn source(&self) -> Arc<LocalHomeDiscoverySource> {
        Arc::new(
            LocalHomeDiscoverySource::new(&self.home_root)
                .expect("create LocalHomeDiscoverySource on synthetic home"),
        )
    }
}

impl Drop for SyntheticHomeFixture {
    fn drop(&mut self) {
        if let Some(parent) = self.home_root.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
        let _ = std::fs::remove_dir_all(&self.outside_root);
    }
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(path, content).expect("write fixture file");
}

fn new_empty_registry() -> ProjectRegistry {
    ProjectRegistry::new(
        Arc::new(InMemoryProjectStore::new()),
        Arc::new(InMemoryKnowledgeBase::new()),
        Arc::new(NoopGitLogReader),
    )
}

async fn ingest_one_burst(
    history: Arc<dyn HistoryStore>,
    text: &str,
) -> anvil_messages::MessageBurst {
    let (ingress, mut burst_rx) = MessageIngress::spawn(
        history,
        BurstConfig {
            quiet_window: Duration::from_millis(15),
            max_window: Duration::from_millis(80),
            max_messages: 4,
        },
    )
    .expect("spawn ingress");
    ingress
        .ingest(anvil_messages::InboundMessage::user(text))
        .await
        .expect("ingest message");
    ingress.flush_now().await.expect("flush burst");
    let burst = tokio::time::timeout(Duration::from_secs(2), burst_rx.recv())
        .await
        .expect("burst timeout")
        .expect("burst received");
    let _ = ingress.shutdown().await;
    burst
}

#[tokio::test]
async fn local_home_source_enforces_exclusions_symlinks_and_minimal_metadata() {
    let fixture = SyntheticHomeFixture::create();
    let src = fixture.source();

    // 1. Root ls excludes hidden dot-dirs (.ssh, .aws, .gnupg, .config) and secret/credential trees.
    let root_entries = src.ls("", 40).await.expect("ls root");
    let root_names: Vec<&str> = root_entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(root_names, vec!["CodingFiles"]);

    // 2. Project ls excludes .git, .env, api.key, service-account.json, and target/.
    let pulse_entries = src
        .ls("CodingFiles/HAZYFORGE/pulsecheck", 40)
        .await
        .expect("ls pulsecheck");
    let pulse_names: BTreeSet<&str> = pulse_entries.iter().map(|e| e.name.as_str()).collect();
    assert!(pulse_names.contains("Cargo.toml"));
    assert!(pulse_names.contains("README.md"));
    for forbidden in [".git", ".env", "api.key", "service-account.json", "target"] {
        assert!(
            !pulse_names.contains(forbidden),
            "excluded entry '{forbidden}' leaked into ls output: {pulse_names:?}"
        );
    }

    // 3. find locates valid projects and NEVER surfaces excluded, generated, or symlinked trees.
    let found_pulse = src.find("", "pulsecheck", 6, 40).await.expect("find pulsecheck");
    let found_paths: Vec<&str> = found_pulse.iter().map(|e| e.rel_path.as_str()).collect();
    assert_eq!(found_paths, vec!["CodingFiles/HAZYFORGE/pulsecheck"]);

    let found_trade = src.find("", "hazy-trade", 6, 40).await.expect("find hazy-trade");
    let trade_paths: BTreeSet<&str> = found_trade.iter().map(|e| e.rel_path.as_str()).collect();
    assert_eq!(
        trade_paths,
        BTreeSet::from([
            "CodingFiles/HAZYFORGE/hazy-trade",
            "CodingFiles/PROJECTS/hazy-trade-mobile",
        ])
    );

    // 4. grep matches safe manifests ONLY and never leaks raw line text or secrets.
    let grep_hits = src.grep("", "pulsecheck", 40).await.expect("grep pulsecheck");
    assert!(!grep_hits.is_empty());
    assert!(
        grep_hits
            .iter()
            .all(|h| h.project_dir == "CodingFiles/HAZYFORGE/pulsecheck"),
        "grep leaked outside valid project: {grep_hits:?}"
    );
    let grep_json = serde_json::to_string(&grep_hits).expect("serialize grep hits");
    for forbidden_secret in [
        "DO_NOT_LEAK_ENV_SECRET",
        "SUPER_SECRET_TOKEN_12345",
        "PULSECHECK_AWS_SECRET",
        "OUTSIDE_SECRET_SENTINEL",
        "name = \"pulsecheck\"",
    ] {
        assert!(
            !grep_json.contains(forbidden_secret),
            "grep output leaked content '{forbidden_secret}': {grep_json}"
        );
    }

    // 5. inspect_candidate blocks excluded folders, parent traversal, absolute escapes, and symlinks!
    for blocked in [
        ".ssh",
        ".aws",
        ".config/pulsecheck",
        "secrets/pulsecheck",
        "credentials/hazy-trade",
        "CodingFiles/node_modules/hazy-trade",
        "CodingFiles/dist/pulsecheck",
        "CodingFiles/HAZYFORGE/pulsecheck/target",
        "../outside-secret-repo",
        "/etc",
        "",
    ] {
        assert!(
            src.inspect_candidate(blocked).await.is_err(),
            "expected inspect_candidate('{blocked}') to be rejected"
        );
    }

    #[cfg(unix)]
    {
        let escape_err = src
            .inspect_candidate("CodingFiles/pulsecheck-escape")
            .await
            .expect_err("symlink outside search root must be rejected");
        assert!(
            escape_err.contains("escape") || escape_err.contains("outside"),
            "unexpected escape error: {escape_err}"
        );

        let excluded_link_err = src
            .inspect_candidate("CodingFiles/ssh-escape")
            .await
            .expect_err("symlink into excluded dir must be rejected");
        assert!(
            excluded_link_err.contains("excluded"),
            "unexpected excluded-symlink error: {excluded_link_err}"
        );
    }

    // 6. Worktree branch read stays strictly confined inside root.
    let wt_ok = src
        .inspect_candidate("CodingFiles/worktree-demo")
        .await
        .expect("inspect inner worktree");
    assert!(wt_ok.is_git_repo);
    assert_eq!(wt_ok.branch.as_deref(), Some("main"));

    let wt_evil = src
        .inspect_candidate("CodingFiles/evil-worktree")
        .await
        .expect("inspect evil worktree dir");
    assert_eq!(
        wt_evil.branch, None,
        "git worktree pointer escaping root must never read external HEAD"
    );

    // 7. Minimal candidate metadata check: ONLY exact allowed JSON keys exist.
    let candidate = src
        .inspect_candidate("CodingFiles/HAZYFORGE/pulsecheck")
        .await
        .expect("inspect valid pulsecheck");
    assert_eq!(candidate.name, "pulsecheck");
    assert_eq!(candidate.source, "local-home");
    assert!(candidate.is_git_repo);
    assert_eq!(candidate.branch.as_deref(), Some("main"));
    assert_eq!(candidate.stack_hint.as_deref(), Some("Rust"));

    let val = serde_json::to_value(&candidate).expect("serialize candidate");
    let keys: BTreeSet<&str> = val
        .as_object()
        .expect("candidate is JSON object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from(["branch", "is_git_repo", "name", "path", "source", "stack_hint"])
    );
}

#[tokio::test]
async fn single_match_discovery_returns_minimal_candidate_without_auto_adoption() {
    let fixture = SyntheticHomeFixture::create();
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let registry = new_empty_registry();

    // Categorizer explicitly delegates `discover_project` for "pulsecheck".
    let cat_json = json!({
        "clauses": [{
            "subject_kind": "discover_project",
            "project_ref": "pulsecheck",
            "new_project_summary": null,
            "repo_path": null,
            "intent": "question",
            "confidence": "clear",
            "title": "Locate existing pulsecheck repo",
            "directive": "Find my existing pulsecheck project folder on this machine.",
            "priority": 0,
            "target_work_id": null,
            "source_message_ids": ["msg-1"],
            "reasoning": "User explicitly asked to find an existing local repo without giving its path.",
            "clarification_question": null
        }]
    });
    let categorizer = Arc::new(HarnessCategorizer::new(
        MockModel::new().with_text(cat_json.to_string()),
    ));

    // Dedicated read-only discovery harness runs `find` -> `inspect_candidate` -> returns strict JSON.
    // We also include `.ssh` and `CodingFiles/pulsecheck-escape` in the mock final JSON to prove
    // deterministic post-verification strips excluded/escaping paths even if the LLM hallucinates them!
    let disc_model = MockModel::new();
    disc_model
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-1",
                "find",
                json!({
                    "rel_path": "",
                    "query": "pulsecheck",
                    "max_depth": 5,
                    "max_results": 20
                }),
            )],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-2",
                "inspect_candidate",
                json!({
                    "rel_path": "CodingFiles/HAZYFORGE/pulsecheck"
                }),
            )],
        ))
        .push_response(ModelResponse::text(
            json!({
                "candidate_paths": [
                    "CodingFiles/HAZYFORGE/pulsecheck",
                    ".ssh",
                    "CodingFiles/pulsecheck-escape",
                    "CodingFiles/does-not-exist"
                ],
                "summary": "Found one Rust git repository matching pulsecheck."
            })
            .to_string(),
        ));

    let discoverer = Arc::new(HarnessProjectDiscoverer::new(disc_model, fixture.source()));
    let pipeline = BurstPipeline::new(categorizer, Arc::clone(&history), registry.clone())
        .with_project_discoverer(discoverer);

    let burst = ingest_one_burst(
        Arc::clone(&history),
        "Can you find my existing pulsecheck repo on this machine?",
    )
    .await;
    let processed = pipeline.process_burst(&burst).await.expect("process burst");

    // Verify 1 minimal source-verified candidate returned.
    assert_eq!(processed.actions.len(), 1);
    match &processed.actions[0] {
        RouteAction::DiscoveredProjectCandidates {
            query,
            source,
            candidates,
            ..
        } => {
            assert_eq!(query, "pulsecheck");
            assert_eq!(source, "local-home");
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].name, "pulsecheck");
            assert!(candidates[0].is_git_repo);
            assert_eq!(candidates[0].branch.as_deref(), Some("main"));
            assert_eq!(candidates[0].stack_hint.as_deref(), Some("Rust"));
            assert!(candidates[0].path.ends_with("CodingFiles/HAZYFORGE/pulsecheck"));
        }
        other => panic!("expected DiscoveredProjectCandidates, got {other:?}"),
    }

    // Verify ZERO auto-adoption occurred!
    assert!(
        registry.list_projects().await.unwrap().is_empty(),
        "discovery must NEVER auto-adopt or register any project!"
    );

    // Verify outbound confirmation message asks user before adopting.
    assert_eq!(processed.replies.len(), 1);
    assert_eq!(processed.replies[0].lane, "discovery");
    assert!(processed.replies[0].content.contains("pulsecheck"));
    assert!(
        processed.replies[0]
            .content
            .contains("Nothing was adopted automatically")
    );
}

#[tokio::test]
async fn ambiguous_multi_match_returns_all_minimal_candidates_without_auto_adoption() {
    let fixture = SyntheticHomeFixture::create();
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let registry = new_empty_registry();

    let cat_json = json!({
        "clauses": [{
            "subject_kind": "discover_project",
            "project_ref": "hazy-trade",
            "new_project_summary": null,
            "repo_path": null,
            "intent": "question",
            "confidence": "clear",
            "title": "Locate hazy-trade project folders",
            "directive": "Find my hazy-trade project under my home directory.",
            "priority": 0,
            "target_work_id": null,
            "source_message_ids": ["msg-1"],
            "reasoning": "User explicitly asked to locate hazy-trade on disk.",
            "clarification_question": null
        }]
    });
    let categorizer = Arc::new(HarnessCategorizer::new(
        MockModel::new().with_text(cat_json.to_string()),
    ));

    let disc_model = MockModel::new();
    disc_model
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-1",
                "find",
                json!({
                    "rel_path": "",
                    "query": "hazy-trade",
                    "max_depth": 5,
                    "max_results": 20
                }),
            )],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![
                ToolCall::new(
                    "tc-2",
                    "inspect_candidate",
                    json!({ "rel_path": "CodingFiles/HAZYFORGE/hazy-trade" }),
                ),
                ToolCall::new(
                    "tc-3",
                    "inspect_candidate",
                    json!({ "rel_path": "CodingFiles/PROJECTS/hazy-trade-mobile" }),
                ),
            ],
        ))
        .push_response(ModelResponse::text(
            json!({
                "candidate_paths": [
                    "CodingFiles/HAZYFORGE/hazy-trade",
                    "CodingFiles/PROJECTS/hazy-trade-mobile"
                ],
                "summary": "Found two matching hazy-trade repositories (Rust core and Flutter mobile)."
            })
            .to_string(),
        ));

    let discoverer = Arc::new(HarnessProjectDiscoverer::new(disc_model, fixture.source()));
    let pipeline = BurstPipeline::new(categorizer, Arc::clone(&history), registry.clone())
        .with_project_discoverer(discoverer);

    let burst = ingest_one_burst(
        Arc::clone(&history),
        "Find my hazy-trade repo in my home folder.",
    )
    .await;
    let processed = pipeline.process_burst(&burst).await.expect("process burst");

    match &processed.actions[0] {
        RouteAction::DiscoveredProjectCandidates { candidates, .. } => {
            assert_eq!(candidates.len(), 2);
            assert_eq!(candidates[0].name, "hazy-trade");
            assert_eq!(candidates[0].stack_hint.as_deref(), Some("Rust"));
            assert_eq!(candidates[0].branch.as_deref(), Some("main"));
            assert_eq!(candidates[1].name, "hazy-trade-mobile");
            assert_eq!(candidates[1].stack_hint.as_deref(), Some("Flutter/Dart"));
            assert_eq!(candidates[1].branch.as_deref(), Some("develop"));
        }
        other => panic!("expected DiscoveredProjectCandidates, got {other:?}"),
    }

    // Still ZERO auto-adoption!
    assert!(registry.list_projects().await.unwrap().is_empty());

    // Confirmation message lists both numbered candidates for disambiguation.
    assert_eq!(processed.replies.len(), 1);
    let reply = &processed.replies[0].content;
    assert!(reply.contains("1. `hazy-trade`"));
    assert!(reply.contains("2. `hazy-trade-mobile`"));
    assert!(reply.contains("Nothing was adopted automatically"));
}

struct CountingSpyDiscoverer {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ProjectDiscoverer for CountingSpyDiscoverer {
    async fn discover(
        &self,
        _request: &ProjectDiscoveryRequest,
        _events: Option<&broadcast::Sender<anvil_categorizer::CategorizerEvent>>,
    ) -> anvil_categorizer::Result<ProjectDiscoveryResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        panic!("ProjectDiscoverer must NOT be invoked for non-search messages!");
    }
}

#[tokio::test]
async fn no_search_messages_never_invoke_discoverer() {
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let registry = new_empty_registry();
    registry
        .register_project(Project::new("hazy-chat", "Hazy Chat").with_summary("Encrypted chat app"))
        .await
        .unwrap();

    // Verify prompt rules explicitly forbid casual mentions & style references from triggering discovery.
    assert!(CATEGORIZER_SYSTEM_PROMPT.contains("discover_project"));
    assert!(CATEGORIZER_SYSTEM_PROMPT.contains("NEVER emit `discover_project` for casual mentions"));

    let spy_calls = Arc::new(AtomicUsize::new(0));
    let spy = Arc::new(CountingSpyDiscoverer {
        calls: Arc::clone(&spy_calls),
    });

    // Turn 1: Style reference mentioning an untracked project (`hazy-trade`) -> routes only to `hazy-chat`.
    // Turn 2: General conceptual question -> `general`.
    // Turn 3: Casual mention of unknown project (`mystery-app`) without asking to search -> `unsure`.
    let cat_model = MockModel::new();
    cat_model
        .push_response(ModelResponse::text(
            json!({
                "clauses": [{
                    "subject_kind": "project",
                    "project_ref": "hazy-chat",
                    "new_project_summary": null,
                    "repo_path": null,
                    "intent": "new_work",
                    "confidence": "clear",
                    "title": "Design hazy-chat icon in hazy-trade style",
                    "directive": "Design a hazy-chat icon inspired by hazy-trade styling.",
                    "priority": 0,
                    "target_work_id": null,
                    "source_message_ids": ["msg-1"],
                    "reasoning": "hazy-trade is only a style reference; do not search disk.",
                    "clarification_question": null
                }]
            })
            .to_string(),
        ))
        .push_response(ModelResponse::text(
            json!({
                "clauses": [{
                    "subject_kind": "general",
                    "project_ref": null,
                    "new_project_summary": null,
                    "repo_path": null,
                    "intent": "question",
                    "confidence": "clear",
                    "title": "Explain git worktrees",
                    "directive": "What is a git worktree?",
                    "priority": 0,
                    "target_work_id": null,
                    "source_message_ids": ["msg-2"],
                    "reasoning": "General conceptual question.",
                    "clarification_question": null
                }]
            })
            .to_string(),
        ))
        .push_response(ModelResponse::text(
            json!({
                "clauses": [{
                    "subject_kind": "unsure",
                    "project_ref": null,
                    "new_project_summary": null,
                    "repo_path": null,
                    "intent": "new_work",
                    "confidence": "ambiguous",
                    "title": "Clarify mystery-app reference",
                    "directive": "Fix the parser bug in mystery-app.",
                    "priority": 0,
                    "target_work_id": null,
                    "source_message_ids": ["msg-3"],
                    "reasoning": "Casual unknown project mention without an explicit request to search disk.",
                    "clarification_question": "I don't track `mystery-app` yet — should I create a new project or search your home directory for it?"
                }]
            })
            .to_string(),
        ));

    let categorizer = Arc::new(HarnessCategorizer::new(cat_model));
    let pipeline = BurstPipeline::new(categorizer, Arc::clone(&history), registry)
        .with_project_discoverer(spy);

    for msg in [
        "In the same style of hazy-trade I need a hazy-chat icon",
        "What is a git worktree?",
        "Fix the parser bug in mystery-app",
    ] {
        let burst = ingest_one_burst(Arc::clone(&history), msg).await;
        pipeline.process_burst(&burst).await.expect("process non-search burst");
    }

    assert_eq!(
        spy_calls.load(Ordering::SeqCst),
        0,
        "discoverer must never be called for style refs, general Q, or casual unknown mentions"
    );
}

#[test]
fn discovery_harness_tool_surface_is_strictly_read_only_without_shell() {
    let specs = HarnessProjectDiscoverer::<MockModel>::build_tool_specs();
    let actual_names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(actual_names, DISCOVERY_TOOL_NAMES);
    assert_eq!(
        actual_names,
        vec!["ls", "find", "grep", "inspect_candidate"]
    );

    let forbidden_tools = [
        "bash",
        "sh",
        "shell",
        "exec",
        "run_command",
        "write_file",
        "edit_file",
        "read_file",
        "adopt",
        "adopt_repo",
        "register_project",
        "bind_workspace",
    ];
    for spec in &specs {
        assert!(
            !forbidden_tools.contains(&spec.name.as_str()),
            "forbidden tool '{}' registered on discovery harness",
            spec.name
        );
        assert_eq!(
            spec.parameters
                .get("additionalProperties")
                .and_then(Value::as_bool),
            Some(false),
            "tool '{}' must set additionalProperties=false",
            spec.name
        );
        let props = spec
            .parameters
            .get("properties")
            .and_then(Value::as_object)
            .expect("tool has properties");
        let required: BTreeSet<&str> = spec
            .parameters
            .get("required")
            .and_then(Value::as_array)
            .expect("tool has required")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for prop_key in props.keys() {
            assert!(
                required.contains(prop_key.as_str()),
                "tool '{}' property '{}' missing from required",
                spec.name,
                prop_key
            );
        }
    }
}

#[test]
fn strict_openai_schema_accepts_discover_project_and_discovery_output() {
    let cut_schema = strict_openai_schema::<StrictCutBurst>();
    assert_strict_recursive(&cut_schema, "StrictCutBurst");
    let cut_json = serde_json::to_string(&cut_schema).expect("serialize StrictCutBurst schema");
    assert!(
        cut_json.contains("\"discover_project\""),
        "StrictCutBurst schema missing discover_project enum variant"
    );

    let disc_schema = strict_openai_schema::<StrictDiscoveryOutput>();
    assert_strict_recursive(&disc_schema, "StrictDiscoveryOutput");
}

#[tokio::test]
async fn zero_match_and_grep_tool_discovery_stay_read_only_and_minimal() {
    let fixture = SyntheticHomeFixture::create();
    let history: Arc<dyn HistoryStore> = Arc::new(InMemoryHistoryStore::new());
    let registry = new_empty_registry();

    // 1. Grep-driven discovery (user searches by description "uptime monitor" -> grep finds README -> inspect_candidate)
    let cat_model = MockModel::new();
    cat_model
        .push_response(ModelResponse::text(
            json!({
                "clauses": [{
                    "subject_kind": "discover_project",
                    "project_ref": "uptime monitor",
                    "new_project_summary": null,
                    "repo_path": null,
                    "intent": "question",
                    "confidence": "clear",
                    "title": "Locate uptime monitor project",
                    "directive": "Find my uptime monitor CLI project on this machine.",
                    "priority": 0,
                    "target_work_id": null,
                    "source_message_ids": ["msg-1"],
                    "reasoning": "User explicitly asked to locate an existing project by description.",
                    "clarification_question": null
                }]
            })
            .to_string(),
        ))
        .push_response(ModelResponse::text(
            json!({
                "clauses": [{
                    "subject_kind": "discover_project",
                    "project_ref": "nonexistent-nebula",
                    "new_project_summary": null,
                    "repo_path": null,
                    "intent": "question",
                    "confidence": "clear",
                    "title": "Locate nonexistent-nebula repo",
                    "directive": "Search my home folder for nonexistent-nebula.",
                    "priority": 0,
                    "target_work_id": null,
                    "source_message_ids": ["msg-2"],
                    "reasoning": "User explicitly asked to search for an existing repo.",
                    "clarification_question": null
                }]
            })
            .to_string(),
        ));

    let disc_model = MockModel::new();
    disc_model
        // Run 1: grep + inspect_candidate
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-g1",
                "grep",
                json!({
                    "rel_path": "",
                    "query": "uptime monitor",
                    "max_results": 10
                }),
            )],
        ))
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-g2",
                "inspect_candidate",
                json!({ "rel_path": "CodingFiles/HAZYFORGE/pulsecheck" }),
            )],
        ))
        .push_response(ModelResponse::text(
            json!({
                "candidate_paths": ["CodingFiles/HAZYFORGE/pulsecheck"],
                "summary": "Matched pulsecheck via README manifest location."
            })
            .to_string(),
        ))
        // Run 2: zero-match find -> empty candidates
        .push_response(ModelResponse::tool_calls(
            "",
            vec![ToolCall::new(
                "tc-z1",
                "find",
                json!({
                    "rel_path": "",
                    "query": "nonexistent-nebula",
                    "max_depth": 5,
                    "max_results": 20
                }),
            )],
        ))
        .push_response(ModelResponse::text(
            json!({
                "candidate_paths": [],
                "summary": "No matching directories found under local-home."
            })
            .to_string(),
        ));

    let categorizer = Arc::new(HarnessCategorizer::new(cat_model));
    let discoverer = Arc::new(HarnessProjectDiscoverer::new(disc_model, fixture.source()));
    let pipeline = BurstPipeline::new(categorizer, Arc::clone(&history), registry.clone())
        .with_project_discoverer(discoverer);

    let b1 = ingest_one_burst(
        Arc::clone(&history),
        "Find my uptime monitor CLI project on this machine",
    )
    .await;
    let p1 = pipeline.process_burst(&b1).await.expect("process grep burst");
    match &p1.actions[0] {
        RouteAction::DiscoveredProjectCandidates { candidates, .. } => {
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].name, "pulsecheck");
        }
        other => panic!("expected DiscoveredProjectCandidates, got {other:?}"),
    }

    let b2 = ingest_one_burst(
        Arc::clone(&history),
        "Search my home folder for nonexistent-nebula",
    )
    .await;
    let p2 = pipeline.process_burst(&b2).await.expect("process zero-match burst");
    match &p2.actions[0] {
        RouteAction::DiscoveredProjectCandidates { candidates, .. } => {
            assert!(candidates.is_empty());
        }
        other => panic!("expected empty DiscoveredProjectCandidates, got {other:?}"),
    }
    assert!(p2.replies[0].content.contains("Nothing was adopted automatically"));
    assert!(registry.list_projects().await.unwrap().is_empty());
}

#[test]
fn default_home_source_resolves_home_root_without_crawling() {
    // Only verifies path resolution to $HOME without running ls/find/grep against the real home dir.
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
        && Path::new(&home).is_dir()
    {
        let src = LocalHomeDiscoverySource::from_home().expect("resolve $HOME");
        assert_eq!(src.source_id(), "local-home");
        assert_eq!(
            src.root(),
            std::fs::canonicalize(&home).expect("canonical $HOME").as_path()
        );
    }
}

fn assert_strict_recursive(node: &Value, path: &str) {
    let Some(obj) = node.as_object() else {
        return;
    };
    for forbidden in ["$schema", "title", "default", "format", "minimum", "maximum", "oneOf"] {
        assert!(
            !obj.contains_key(forbidden),
            "forbidden strict-mode keyword '{forbidden}' found at {path}: {node}"
        );
    }
    if obj.contains_key("$ref") {
        assert_eq!(obj.len(), 1, "$ref at {path} must not have sibling keys");
        return;
    }
    if obj.get("type").and_then(Value::as_str) == Some("object") || obj.contains_key("properties") {
        assert_eq!(
            obj.get("additionalProperties").and_then(Value::as_bool),
            Some(false),
            "object at {path} missing additionalProperties=false"
        );
        let props = obj
            .get("properties")
            .and_then(Value::as_object)
            .expect("object has properties");
        let req: Vec<&str> = obj
            .get("required")
            .and_then(Value::as_array)
            .expect("object has required")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for key in props.keys() {
            assert!(
                req.contains(&key.as_str()),
                "property '{key}' at {path} missing from required"
            );
            assert_strict_recursive(&props[key], &format!("{path}.{key}"));
        }
    }
    for defs_key in ["$defs", "definitions"] {
        if let Some(Value::Object(defs)) = obj.get(defs_key) {
            for (k, v) in defs {
                assert_strict_recursive(v, &format!("{path}.{defs_key}.{k}"));
            }
        }
    }
    for comb in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(arr)) = obj.get(comb) {
            for (i, v) in arr.iter().enumerate() {
                assert_strict_recursive(v, &format!("{path}.{comb}[{i}]"));
            }
        }
    }
    if let Some(items) = obj.get("items") {
        assert_strict_recursive(items, &format!("{path}.items"));
    }
}
