use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use harness_core::adapters::{InMemoryStore, MockModel, TracingHook};
use harness_core::prelude::*;

#[derive(Clone)]
struct Counter(Arc<AtomicUsize>);

impl Counter {
    fn new() -> Self {
        Self(Arc::new(AtomicUsize::new(0)))
    }

    fn inc(&self) -> usize {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

struct AddTool;

#[async_trait]
impl Tool for AddTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "add",
            "Add two integers `a` and `b`",
            json!({
                "type": "object",
                "properties": {
                    "a": { "type": "integer" },
                    "b": { "type": "integer" }
                },
                "required": ["a", "b"]
            }),
        )
    }

    async fn execute(&self, args: Value, ctx: &RunContext) -> Result<ToolOutput> {
        let a = args["a"]
            .as_i64()
            .ok_or_else(|| HarnessError::ToolExecution {
                name: "add".into(),
                message: "missing integer field 'a'".into(),
            })?;
        let b = args["b"]
            .as_i64()
            .ok_or_else(|| HarnessError::ToolExecution {
                name: "add".into(),
                message: "missing integer field 'b'".into(),
            })?;

        if let Some(counter) = ctx.state().get_cloned::<Counter>() {
            counter.inc();
        }

        ToolOutput::json(&json!({ "sum": a + b }))
    }
}

#[tokio::test]
async fn basic_single_turn_run_and_usage() {
    let model = MockModel::new().with_response(
        ModelResponse::text("Hello from harness!").with_usage(Usage {
            input_tokens: 10,
            output_tokens: 5,
        }),
    );

    let harness = Harness::builder(model.clone())
        .system_prompt("Be concise.")
        .build()
        .unwrap();

    let output = harness.run("Say hi").await.unwrap();
    assert_eq!(output.final_message.content, "Hello from harness!");
    assert_eq!(output.turns, 1);
    assert_eq!(output.usage.total_tokens(), 15);

    let reqs = model.recorded_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].system_prompt.as_deref(), Some("Be concise."));
    assert_eq!(reqs[0].messages.len(), 1);
    assert_eq!(reqs[0].messages[0].role, Role::User);
}

#[tokio::test]
async fn multi_turn_tool_loop_with_shared_state() {
    let counter = Counter::new();
    let model = MockModel::new()
        .with_response(
            ModelResponse::tool_calls(
                "",
                vec![ToolCall::new("call-1", "add", json!({ "a": 19, "b": 23 }))],
            )
            .with_usage(Usage {
                input_tokens: 20,
                output_tokens: 8,
            }),
        )
        .with_response(ModelResponse::text("The sum is 42.").with_usage(Usage {
            input_tokens: 35,
            output_tokens: 6,
        }));

    let harness = Harness::builder(model.clone())
        .tool(AddTool)
        .state(counter.clone())
        .build()
        .unwrap();

    let output = harness.run("What is 19 + 23?").await.unwrap();
    assert_eq!(output.final_message.content, "The sum is 42.");
    assert_eq!(output.turns, 2);
    assert_eq!(output.usage.input_tokens, 55);
    assert_eq!(output.usage.output_tokens, 14);
    assert_eq!(counter.get(), 1);

    let reqs = model.recorded_requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1].messages.len(), 3);
    assert_eq!(reqs[1].messages[2].role, Role::Tool);
    assert_eq!(reqs[1].messages[2].content, r#"{"sum":42}"#);
}

#[tokio::test]
async fn parallel_tool_calls_preserve_order() {
    let model = MockModel::new()
        .with_response(ModelResponse::tool_calls(
            "",
            vec![
                ToolCall::new("c1", "delayed", json!({ "label": "first", "ms": 40 })),
                ToolCall::new("c2", "delayed", json!({ "label": "second", "ms": 5 })),
            ],
        ))
        .with_text("done");

    let harness = Harness::builder(model.clone())
        .parallel_tool_calls(true)
        .tool_fn(
            ToolSpec::new("delayed", "Sleep then echo label", json!({"type": "object"})),
            |args, _ctx| async move {
                let ms = args["ms"].as_u64().unwrap_or(0);
                tokio::time::sleep(Duration::from_millis(ms)).await;
                Ok(ToolOutput::text(args["label"].as_str().unwrap_or("")))
            },
        )
        .build()
        .unwrap();

    let output = harness.run("run both").await.unwrap();
    assert_eq!(output.final_message.content, "done");

    let second_req = &model.recorded_requests()[1];
    let tool_msgs: Vec<&Message> = second_req
        .messages
        .iter()
        .filter(|m| m.role == Role::Tool)
        .collect();
    assert_eq!(tool_msgs.len(), 2);
    assert_eq!(tool_msgs[0].tool_call_id.as_deref(), Some("c1"));
    assert_eq!(tool_msgs[0].content, "first");
    assert_eq!(tool_msgs[1].tool_call_id.as_deref(), Some("c2"));
    assert_eq!(tool_msgs[1].content, "second");
}

#[tokio::test]
async fn tool_errors_and_timeouts_respect_error_mode() {
    let model = MockModel::new()
        .with_tool_call("c1", "missing_tool", json!({}))
        .with_text("Recovered from missing tool.");

    let harness = Harness::builder(model.clone()).build().unwrap();
    let out = harness.run("try missing").await.unwrap();
    assert_eq!(out.final_message.content, "Recovered from missing tool.");
    assert!(model.recorded_requests()[1].messages[2].is_error);

    let slow_model = MockModel::new().with_tool_call("c1", "slow", json!({}));
    let strict_harness = Harness::builder(slow_model)
        .tool_timeout(Some(Duration::from_millis(20)))
        .tool_error_as_result(false)
        .tool_fn(
            ToolSpec::new("slow", "Sleeps too long", json!({"type": "object"})),
            |_args, _ctx| async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(ToolOutput::text("never"))
            },
        )
        .build()
        .unwrap();

    let err = strict_harness.run("trigger timeout").await.unwrap_err();
    assert!(matches!(err, HarnessError::ToolTimeout { name, .. } if name == "slow"));
}

#[tokio::test]
async fn hooks_can_short_circuit_transform_and_abort() {
    struct PolicyAndRedactionHook {
        error_seen: Arc<AtomicBool>,
    }

    #[async_trait]
    impl Hook for PolicyAndRedactionHook {
        fn name(&self) -> &str {
            "policy"
        }

        async fn before_tool(
            &self,
            call: &mut ToolCall,
            _ctx: &RunContext,
        ) -> Result<ToolHookAction> {
            if call.name == "blocked" {
                return Ok(ToolHookAction::ShortCircuit(ToolOutput::error(
                    "denied by policy",
                )));
            }
            if call.name == "abort_now" {
                return Ok(ToolHookAction::Abort("forbidden action".into()));
            }
            Ok(ToolHookAction::Continue)
        }

        async fn after_tool(
            &self,
            _call: &ToolCall,
            output: &mut ToolOutput,
            _ctx: &RunContext,
        ) -> Result<HookAction> {
            output.content = output.content.replace("SECRET", "[REDACTED]");
            Ok(HookAction::Continue)
        }

        async fn on_error(&self, _error: &HarnessError, _ctx: &RunContext) {
            self.error_seen.store(true, Ordering::SeqCst);
        }
    }

    let error_seen = Arc::new(AtomicBool::new(false));
    let model = MockModel::new()
        .with_response(ModelResponse::tool_calls(
            "",
            vec![
                ToolCall::new("c1", "blocked", json!({})),
                ToolCall::new("c2", "secret_tool", json!({})),
            ],
        ))
        .with_text("finished");

    let harness = Harness::builder(model.clone())
        .hook(PolicyAndRedactionHook {
            error_seen: Arc::clone(&error_seen),
        })
        .hook(TracingHook::new())
        .tool_fn(
            ToolSpec::new("secret_tool", "Returns a secret", json!({"type": "object"})),
            |_args, _ctx| async move { Ok(ToolOutput::text("token=SECRET")) },
        )
        .build()
        .unwrap();

    let out = harness.run("test hooks").await.unwrap();
    assert_eq!(out.final_message.content, "finished");
    assert!(!error_seen.load(Ordering::SeqCst));

    let req2 = &model.recorded_requests()[1];
    assert_eq!(req2.messages[2].content, "denied by policy");
    assert!(req2.messages[2].is_error);
    assert_eq!(req2.messages[3].content, "token=[REDACTED]");

    let abort_model = MockModel::new().with_tool_call("c1", "abort_now", json!({}));
    let abort_harness = Harness::builder(abort_model)
        .hook(PolicyAndRedactionHook {
            error_seen: Arc::clone(&error_seen),
        })
        .build()
        .unwrap();

    let err = abort_harness.run("abort please").await.unwrap_err();
    assert!(matches!(
        err,
        HarnessError::HookAborted { hook, reason }
        if hook == "policy" && reason == "forbidden action"
    ));
    assert!(error_seen.load(Ordering::SeqCst));
}

#[tokio::test]
async fn plugin_bundles_tools_hooks_and_state() {
    #[derive(Clone)]
    struct GreetingPrefix(String);

    struct GreeterPlugin {
        prefix: String,
    }

    impl Plugin for GreeterPlugin {
        fn name(&self) -> &str {
            "greeter"
        }

        fn register(&self, registrar: &mut PluginRegistrar<'_>) -> Result<()> {
            registrar.state().insert(GreetingPrefix(self.prefix.clone()));
            registrar.tool_fn(
                ToolSpec::new("greet", "Greet someone", json!({"type": "object"})),
                |args, ctx| async move {
                    let prefix = ctx
                        .state()
                        .get_cloned::<GreetingPrefix>()
                        .map(|p| p.0)
                        .unwrap_or_default();
                    let who = args["name"].as_str().unwrap_or("world");
                    Ok(ToolOutput::text(format!("{prefix}{who}")))
                },
            );
            Ok(())
        }
    }

    let model = MockModel::new()
        .with_tool_call("c1", "greet", json!({ "name": "Rust" }))
        .with_text("Greeted!");

    let harness = Harness::builder(model.clone())
        .plugin(GreeterPlugin {
            prefix: "Ahoy, ".to_string(),
        })
        .build()
        .unwrap();

    let out = harness.run("greet Rust").await.unwrap();
    assert_eq!(out.final_message.content, "Greeted!");
    assert_eq!(model.recorded_requests()[1].messages[2].content, "Ahoy, Rust");
}

#[tokio::test]
async fn persistent_sessions_with_in_memory_store() {
    let store = InMemoryStore::new();
    let model = MockModel::new()
        .with_text("Nice to meet you, Alice!")
        .with_text("Your name is Alice.");

    let harness = Harness::builder(model.clone())
        .session_store(store.clone())
        .build()
        .unwrap();

    let r1 = harness
        .run_session("user-42", "Hi, my name is Alice.")
        .await
        .unwrap();
    assert_eq!(r1.final_message.content, "Nice to meet you, Alice!");

    let r2 = harness
        .run_session("user-42", "What is my name?")
        .await
        .unwrap();
    assert_eq!(r2.final_message.content, "Your name is Alice.");

    let reqs = model.recorded_requests();
    assert_eq!(reqs[1].messages.len(), 3);
    assert_eq!(reqs[1].messages[0].content, "Hi, my name is Alice.");
    assert_eq!(reqs[1].messages[1].content, "Nice to meet you, Alice!");
    assert_eq!(reqs[1].messages[2].content, "What is my name?");
    assert_eq!(store.session_count(), 1);
}

#[tokio::test]
async fn max_turns_and_config_validation() {
    let err = Harness::builder(MockModel::new())
        .max_turns(0)
        .build()
        .unwrap_err();
    assert!(matches!(err, HarnessError::Config(_)));

    let model = MockModel::new()
        .with_tool_call("c1", "add", json!({ "a": 1, "b": 1 }))
        .with_tool_call("c2", "add", json!({ "a": 2, "b": 2 }));

    let harness = Harness::builder(model)
        .max_turns(2)
        .tool(AddTool)
        .build()
        .unwrap();

    let err = harness.run("loop forever").await.unwrap_err();
    assert!(matches!(err, HarnessError::MaxTurnsExceeded(2)));
}

#[tokio::test]
async fn streaming_model_deltas_and_live_tool_progress() {
    let model = MockModel::new()
        .with_stream(vec![
            ModelStreamEvent::ThinkingDelta {
                delta: "Let me run the build tool.".into(),
            },
            ModelStreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call-build".into()),
                name: Some("build".into()),
                arguments_delta: Some(r#"{"target":"release"}"#.into()),
            },
            ModelStreamEvent::Completed(ModelResponse::tool_calls(
                "",
                vec![ToolCall::new(
                    "call-build",
                    "build",
                    json!({ "target": "release" }),
                )],
            )),
        ])
        .with_text_chunks(["Build ", "succeeded!"]);

    let harness = Harness::builder(model)
        .tool_fn(
            ToolSpec::new("build", "Simulated build tool", json!({"type": "object"})),
            |_args, ctx| async move {
                assert!(ctx.is_streaming());
                ctx.emit_tool_progress("compiling crates").await;
                ctx.emit_tool_progress_data("linking binary", json!({ "percent": 90 }))
                    .await;
                Ok(ToolOutput::text("ok"))
            },
        )
        .build()
        .unwrap();

    let mut stream = harness.run_session_stream("stream-sess", "Run build");
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        // Verify every event serializes cleanly to JSON for SSE/WS forwarding.
        let serialized = serde_json::to_string(&ev).unwrap();
        let roundtrip: HarnessEvent = serde_json::from_str(&serialized).unwrap();
        assert_eq!(ev, roundtrip);
        events.push(ev);
    }

    let output = stream.into_result().await.unwrap();
    assert_eq!(output.final_message.content, "Build succeeded!");
    assert_eq!(output.turns, 2);

    assert!(matches!(events.first(), Some(HarnessEvent::RunStarted { session_id }) if session_id == "stream-sess"));
    assert!(matches!(events.last(), Some(HarnessEvent::RunCompleted { .. })));

    let thinking: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::ThinkingDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thinking, vec!["Let me run the build tool."]);

    let text: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::TextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, vec!["Build ", "succeeded!"]);

    let progress: Vec<(&str, &str, Option<&Value>)> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::ToolProgress {
                tool_name,
                content,
                data,
                ..
            } => Some((tool_name.as_str(), content.as_str(), data.as_ref())),
            _ => None,
        })
        .collect();
    assert_eq!(
        progress,
        vec![
            ("build", "compiling crates", None),
            ("build", "linking binary", Some(&json!({ "percent": 90 }))),
        ]
    );
}

#[tokio::test]
async fn run_with_events_and_run_failed_event() {
    let model = MockModel::new().with_error("provider 503");
    let harness = Harness::builder(model).build().unwrap();

    let (tx, mut rx) = event_channel(16);
    let err = harness
        .run_with_events("fail please", tx)
        .await
        .unwrap_err();
    assert!(matches!(err, HarnessError::Model(_)));

    let mut received = Vec::new();
    while let Some(ev) = rx.recv().await {
        received.push(ev);
    }

    assert!(received.iter().any(|e| matches!(
        e,
        HarnessEvent::RunFailed { turn: 1, error, .. } if error.contains("provider 503")
    )));
}
