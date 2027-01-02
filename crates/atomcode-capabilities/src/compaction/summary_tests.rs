use super::*;
use atomcode_kernel::provider::ReasoningEffort;
use std::collections::VecDeque;
use std::sync::Mutex;

type Reply = Result<Vec<StreamEvent>, ProviderError>;

#[derive(Default)]
struct Probe {
    window: u32,
    max_prompt_bytes: Option<usize>,
    replies: Mutex<VecDeque<Reply>>,
    sent: Mutex<Vec<Vec<Message>>>,
    sent_tools: Mutex<Vec<Vec<String>>>,
    sent_max_tokens: Mutex<Vec<Option<u32>>>,
    sent_thinking: Mutex<Vec<(bool, Option<ReasoningEffort>)>>,
    efforts: Vec<String>,
    max_output: Option<u32>,
}

fn answer(text: &str) -> Reply {
    Ok(vec![
        StreamEvent::TextDelta(text.into()),
        StreamEvent::Done { truncated: false },
    ])
}
fn failure(code: &str, retryable: bool) -> ProviderError {
    ProviderError {
        code: Some(code.into()),
        retryable,
        ..Default::default()
    }
}

#[async_trait]
impl LlmProvider for Probe {
    fn model_name(&self) -> &str {
        "summary-probe"
    }
    fn context_window(&self) -> u32 {
        self.window
    }
    fn default_max_output_tokens(&self) -> Option<u32> {
        self.max_output
    }
    fn effort_levels(&self) -> Vec<String> {
        self.efforts.clone()
    }
    async fn chat_stream(
        &self,
        messages: &[Message],
        tools: &[atomcode_kernel::tool::ToolDef],
        options: &ChatOptions,
    ) -> Result<futures::stream::BoxStream<'static, StreamEvent>, ProviderError> {
        self.sent_tools
            .lock()
            .unwrap()
            .push(tools.iter().map(|t| t.name.clone()).collect());
        assert!(
            options.request_recovery.is_some(),
            "caller must own retries"
        );
        assert_eq!(options.rate_limit_retry_owner, RateLimitRetryOwner::Kernel);
        self.sent_thinking
            .lock()
            .unwrap()
            .push((options.prefer_no_thinking, options.reasoning_effort));
        self.sent_max_tokens
            .lock()
            .unwrap()
            .push(options.max_tokens);
        let count = {
            let mut sent = self.sent.lock().unwrap();
            sent.push(messages.to_vec());
            sent.len()
        };
        if self
            .max_prompt_bytes
            .is_some_and(|limit| messages.iter().map(|m| m.text.len()).sum::<usize>() > limit)
        {
            return Err(failure("context_length_exceeded", false));
        }
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| answer(&format!("summary-{count}")));
        Ok(Box::pin(futures::stream::iter(reply?)))
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn every_segment_including_middle_dialogue_reaches_the_model_and_carries_the_summary() {
    let provider = Probe {
        window: 32_000,
        ..Default::default()
    };
    let span = vec![Message::user(format!(
        "HEAD{}MIDDLE{}TAIL",
        "字".repeat(80_000),
        "z".repeat(160_000)
    ))];
    let result = summarize_span(&provider, &span, None, None, None)
        .await
        .unwrap();
    let sent = provider.sent.lock().unwrap();
    assert!(sent.len() > 2);
    let mut transcript = String::new();
    for (i, prompt) in sent.iter().enumerate() {
        assert!(prompt.iter().map(|m| m.estimate_tokens()).sum::<u32>() <= 22_400);
        let user = &prompt[1].text;
        transcript.push_str(
            user.split_once("Conversation history to summarize:\n\n")
                .unwrap()
                .1,
        );
        if i > 0 {
            assert!(user.contains(&format!("<previous-summary>\nsummary-{i}\n")));
        }
    }
    assert_eq!(
        transcript,
        render_transcript(&span),
        "no byte of dialogue may be discarded"
    );
    assert!(result.ends_with(&format!("summary-{}", sent.len())));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn context_rejection_halves_the_actual_input_and_still_covers_the_whole_transcript() {
    let provider = Probe {
        window: 512_000,
        max_prompt_bytes: Some(30_000),
        ..Default::default()
    };
    let span = vec![Message::user("detail 字\n".repeat(30_000))];
    summarize_span(&provider, &span, None, None, None)
        .await
        .unwrap();
    let sent = provider.sent.lock().unwrap();
    assert!(sent[1][1].text.len() < sent[0][1].text.len());
    let mut accepted = String::new();
    for prompt in sent
        .iter()
        .filter(|p| p.iter().map(|m| m.text.len()).sum::<usize>() <= 30_000)
    {
        accepted.push_str(
            prompt[1]
                .text
                .split_once("Conversation history to summarize:\n\n")
                .unwrap()
                .1,
        );
    }
    assert_eq!(accepted, render_transcript(&span));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_learned_window_includes_the_growing_summary_not_only_new_transcript() {
    let provider = Probe {
        window: 512_000,
        max_prompt_bytes: Some(40_000),
        replies: Mutex::new(
            (0..100)
                .map(|i| answer(&"saved decision ".repeat(((i + 1) * 200).min(800))))
                .collect(),
        ),
        ..Default::default()
    };
    let span = vec![Message::user("dialogue detail\n".repeat(20_000))];
    summarize_span(&provider, &span, None, None, None)
        .await
        .unwrap();
    let sent = provider.sent.lock().unwrap();
    let size = |prompt: &Vec<Message>| prompt.iter().map(|m| m.text.len()).sum::<usize>();
    let first_success = sent
        .iter()
        .position(|prompt| size(prompt) <= 40_000)
        .unwrap();
    assert!(
        first_success > 0,
        "the catalog initially overstates the window"
    );
    let mut accepted = String::new();
    for prompt in &sent[first_success..] {
        assert!(
            size(prompt) <= 40_000,
            "the carried summary must fit within the learned total budget, got {} bytes",
            size(prompt)
        );
        accepted.push_str(
            prompt[1]
                .text
                .split_once("Conversation history to summarize:\n\n")
                .unwrap()
                .1,
        );
    }
    assert_eq!(
        accepted,
        render_transcript(&span),
        "shrinking cannot omit or duplicate dialogue"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn transient_partial_output_is_discarded_before_one_bounded_retry() {
    let provider = Probe {
        replies: Mutex::new(VecDeque::from([
            Ok(vec![
                StreamEvent::TextDelta("BAD PARTIAL".into()),
                StreamEvent::Error(failure("stream_transport_interrupted", false)),
            ]),
            answer("COMPLETE"),
        ])),
        ..Default::default()
    };
    let result = summarize_span(&provider, &[Message::user("design")], None, None, None)
        .await
        .unwrap();
    assert!(result.ends_with("COMPLETE"));
    assert!(!result.contains("BAD PARTIAL"));
    let sent = provider.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0][1].text, sent[1][1].text);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn repeated_transient_failure_stops_after_two_calls_and_preserves_the_reason() {
    let provider = Probe {
        replies: Mutex::new(VecDeque::from([
            Err(failure(STREAM_TRANSPORT_INTERRUPTED_CODE, true)),
            Err(failure(STREAM_TRANSPORT_INTERRUPTED_CODE, true)),
        ])),
        ..Default::default()
    };
    let error = summarize_span(&provider, &[Message::user("design")], None, None, None)
        .await
        .unwrap_err();
    assert_eq!(
        error.diagnostic(),
        atomcode_kernel::message::CompactionDiagnostic::SummaryRequestFailed
    );
    assert_eq!(provider.sent.lock().unwrap().len(), 2);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_service_that_failed_is_not_asked_again_in_other_words() {
    use atomcode_kernel::message::CompactionDiagnostic as D;
    let status = |status| ProviderError {
        http_status: Some(status),
        retryable: true,
        ..Default::default()
    };
    // A wait that ran out was minutes long: once is enough.
    for (error, diagnostic, requests) in [
        (failure(OPEN_TIMEOUT_CODE, true), D::SummaryTimedOut, 1),
        (
            failure(STREAM_IDLE_TIMEOUT_CODE, true),
            D::SummaryTimedOut,
            1,
        ),
        (status(401), D::SummaryAuthenticationFailed, 1),
        (status(429), D::SummaryRateLimited, 2),
        (status(503), D::SummaryRequestFailed, 2),
    ] {
        let provider = Probe {
            replies: Mutex::new((0..4).map(|_| Err(error.clone())).collect()),
            ..Default::default()
        };
        let parent = ParentPromptContext {
            reasoning_effort: None,
            replay: None,
            tools: Arc::new([]),
        };
        let span = vec![Message::user("q")];
        let result = summarize_span(&provider, &span, Some(&span), None, Some(&parent)).await;
        assert_eq!(result.unwrap_err().diagnostic(), diagnostic);
        assert_eq!(provider.sent.lock().unwrap().len(), requests, "{error:?}");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn summary_http_failures_are_actionable_and_terminal_rejections_never_retry() {
    use atomcode_kernel::message::CompactionDiagnostic as D;
    for (status, diagnostic) in [
        (401, D::SummaryAuthenticationFailed),
        (403, D::SummaryAuthenticationFailed),
        (400, D::SummaryRequestRejected),
        (402, D::SummaryRequestRejected),
        (404, D::SummaryRequestRejected),
        (422, D::SummaryRequestRejected),
        (429, D::SummaryRateLimited),
    ] {
        let provider = Probe {
            replies: Mutex::new(VecDeque::from([Err(ProviderError {
                http_status: Some(status),
                retryable: true,
                retry_after_secs: Some(60),
                message: "private provider response must not become UI advice".into(),
                ..Default::default()
            })])),
            ..Default::default()
        };
        let error = summarize_span(
            &provider,
            &[Message::user("retained history")],
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error.diagnostic(), diagnostic);
        assert_eq!(error.http_status(), Some(status));
        assert_eq!(provider.sent.lock().unwrap().len(), 1);
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn terminal_failures_are_not_retried() {
    for reply in [
        Err(failure("unauthorized", false)),
        Ok(vec![StreamEvent::Done { truncated: true }]),
        answer(""),
    ] {
        let provider = Probe {
            replies: Mutex::new(VecDeque::from([reply])),
            ..Default::default()
        };
        assert!(
            summarize_span(&provider, &[Message::user("design")], None, None, None)
                .await
                .is_err()
        );
        assert_eq!(provider.sent.lock().unwrap().len(), 1);
    }
    let provider = Probe {
        replies: Mutex::new(VecDeque::from([Err(ProviderError {
            retryable: true,
            retry_after_secs: Some(60),
            ..Default::default()
        })])),
        ..Default::default()
    };
    assert!(
        summarize_span(&provider, &[Message::user("design")], None, None, None)
            .await
            .is_err()
    );
    assert_eq!(
        provider.sent.lock().unwrap().len(),
        1,
        "never shorten Retry-After to fit the allowance"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_later_window_failure_keeps_the_entire_original_history_in_every_mode() {
    for trigger in [
        CompactTrigger::Manual { focus: None },
        CompactTrigger::Auto { utilization: 1.0 },
        CompactTrigger::Overflow { attempt: 2 },
    ] {
        let provider = Arc::new(Probe {
            window: 32_000,
            replies: Mutex::new(VecDeque::from([
                answer("FIRST WINDOW ONLY"),
                Err(failure("unauthorized", false)),
            ])),
            ..Default::default()
        });
        let strategy = OverflowCompaction::new(StubCompaction::default(), Some(provider.clone()))
            .with_auto_token_limit(Some(1));
        let mut conversation = atomcode_kernel::message::Conversation::new();
        conversation.messages = vec![
            Message::system("persona"),
            Message::user("keep the design"),
            Message::assistant("detail".repeat(100_000), vec![]),
            Message::user("continue"),
        ];
        let before = conversation.messages.clone();
        let floor = conversation.sacred_floor();
        let plan = strategy
            .plan(&CompactionView {
                messages: &conversation.messages,
                trigger,
                ctx_window: 32_000,
                used_tokens: 0,
                utilization: 1.0,
                sacred_floor: floor,
                parent: None,
            })
            .await;
        assert_eq!(provider.sent.lock().unwrap().len(), 2);
        assert!(plan.summary.is_none());
        assert_eq!(plan.drain_to, 0);
        conversation.apply_plan(plan, floor);
        assert_eq!(conversation.messages, before);
    }
}

struct LongThinking;
#[async_trait]
impl LlmProvider for LongThinking {
    fn model_name(&self) -> &str {
        "long-thinking-summary"
    }
    async fn chat_stream(
        &self,
        _: &[Message],
        _: &[atomcode_kernel::tool::ToolDef],
        _: &ChatOptions,
    ) -> Result<futures::stream::BoxStream<'static, StreamEvent>, ProviderError> {
        Ok(Box::pin(futures::stream::unfold(0, |step| async move {
            match step {
                0..=4 => {
                    tokio::time::sleep(Duration::from_secs(240)).await;
                    Some((StreamEvent::Reasoning("progress".into()), step + 1))
                }
                5 => Some((StreamEvent::TextDelta("complete design".into()), 6)),
                6 => Some((StreamEvent::Done { truncated: false }, 7)),
                _ => None,
            }
        })))
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn twenty_minutes_of_progress_can_complete_in_all_compaction_modes() {
    for trigger in [
        CompactTrigger::Manual { focus: None },
        CompactTrigger::Auto { utilization: 1.0 },
        CompactTrigger::Overflow { attempt: 2 },
    ] {
        let strategy =
            OverflowCompaction::new(StubCompaction::default(), Some(Arc::new(LongThinking)))
                .with_auto_token_limit(Some(1));
        let messages = vec![
            Message::system("persona"),
            Message::user("design"),
            Message::assistant("details".repeat(1_000), vec![]),
            Message::user("continue"),
        ];
        let start = tokio::time::Instant::now();
        let plan = strategy
            .plan(&CompactionView {
                messages: &messages,
                trigger,
                ctx_window: 8_000,
                used_tokens: 0,
                utilization: 1.0,
                sacred_floor: 2,
                parent: None,
            })
            .await;
        assert!(plan.summary.unwrap().ends_with("complete design"));
        assert!(plan.diagnostic.is_none());
        assert!(plan.resume_note.is_none(), "no long-thinking reminders");
        assert_eq!(start.elapsed(), Duration::from_secs(1_200));
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn dropping_an_active_summary_cancels_it_without_a_partial_result() {
    let result = tokio::time::timeout(
        Duration::from_secs(500),
        summarize_span(&LongThinking, &[Message::user("design")], None, None, None),
    )
    .await;
    assert!(
        result.is_err(),
        "caller cancellation drops the active summary future"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn summarize_span_fork_replays_the_parent_prefix() {
    let provider = Probe {
        replies: Mutex::new(VecDeque::from([answer("the summary")])),
        ..Default::default()
    };
    let parent = ParentPromptContext {
        reasoning_effort: None,
        replay: None,
        tools: Arc::new([atomcode_kernel::tool::ToolDef {
            name: "bash".into(),
            description: "run a command".into(),
            parameters: serde_json::json!({}),
        }]),
    };
    // The span IS the parent conversation's prefix (system prompt included):
    // replaying it verbatim is what makes the fork's request share the
    // parent's cached prefix from token 0.
    let span = vec![
        Message::system("parent persona"),
        Message::user("q"),
        Message::assistant("a", vec![]),
    ];
    let body = summarize_span(&provider, &span, Some(&span), Some("errors"), Some(&parent))
        .await
        .unwrap();
    let sent = provider.sent.lock().unwrap();
    assert_eq!(sent[0][0].text, "parent persona");
    assert_eq!(sent[0][1].text, "q");
    assert_eq!(sent[0][2].text, "a");
    assert!(
        sent[0].last().unwrap().text.contains("errors"),
        "{}",
        sent[0].last().unwrap().text
    );
    assert_eq!(sent[0].len(), span.len() + 1);
    assert_eq!(
        provider.sent_tools.lock().unwrap()[0],
        vec!["bash".to_string()],
        "the fork must replay the parent's advertised tool set verbatim"
    );
    assert!(body.contains("the summary"));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn summarize_span_fork_overflows_into_the_transcript_path() {
    // The fork replays the span verbatim; a span that never fit the window
    // overflows the fork and falls back to the rendered-transcript summarizer
    // (whose first request re-runs with the dedicated summarizer prompt).
    let provider = Probe {
        replies: Mutex::new(VecDeque::from([
            Err(failure("context_length_exceeded", false)),
            answer("recovered summary"),
        ])),
        ..Default::default()
    };
    let parent = ParentPromptContext {
        reasoning_effort: None,
        replay: None,
        tools: Arc::new([]),
    };
    // The span IS the parent conversation's prefix (system prompt included).
    let span = vec![Message::system("parent persona"), Message::user("q")];
    let body = summarize_span(&provider, &span, Some(&span), Some("errors"), Some(&parent))
        .await
        .unwrap();
    assert!(body.contains("recovered summary"));
    let sent = provider.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[0][0].text, "parent persona",
        "the fork must be attempted before the transcript fallback"
    );
    assert_eq!(sent[1][0].text, SUMMARY_SYSTEM_PROMPT);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn summarize_span_fork_replays_full_prefix_longer_than_span() {
    // The drained span is a SUFFIX of the parent prefix: the fork must
    // replay the FULL prefix (including the pre-floor messages) — a
    // regression back to span-only replay drops the sacred first task.
    let provider = Probe {
        replies: Mutex::new(VecDeque::from([answer("the summary")])),
        ..Default::default()
    };
    let parent = ParentPromptContext {
        reasoning_effort: None,
        replay: None,
        tools: Arc::new([]),
    };
    let prefix = vec![
        Message::system("persona"),
        Message::user("first task"),
        Message::assistant("mid", vec![]),
    ];
    let span = &prefix[1..];
    let body = summarize_span(
        &provider,
        span,
        Some(&prefix),
        Some("errors"),
        Some(&parent),
    )
    .await
    .unwrap();
    assert!(body.contains("the summary"));
    let sent = provider.sent.lock().unwrap();
    assert_eq!(sent[0].len(), prefix.len() + 1);
    assert_eq!(sent[0][0].text, "persona");
    assert_eq!(sent[0][1].text, "first task");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn summarize_span_fork_falls_back_when_its_request_is_refused() {
    // The injected tool set adds failure modes the tool-free transcript
    // path does not have — a failure of the request itself (e.g. a non-overflow
    // gateway rejection) hands the work to the transcript summarizer instead of
    // degrading /compact to stubs.
    let provider = Probe {
        replies: Mutex::new(VecDeque::from([
            Err(failure("unauthorized", false)),
            answer("recovered summary"),
        ])),
        ..Default::default()
    };
    let parent = ParentPromptContext {
        reasoning_effort: None,
        replay: None,
        tools: Arc::new([]),
    };
    let span = vec![Message::user("q")];
    let body = summarize_span(&provider, &span, Some(&span), Some("errors"), Some(&parent))
        .await
        .unwrap();
    assert!(body.contains("recovered summary"));
    let sent = provider.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[0][0].text, "q",
        "the fork must be attempted before the transcript fallback"
    );
    assert_eq!(sent[1][0].text, SUMMARY_SYSTEM_PROMPT);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn summarize_span_fork_rejects_tool_calls_with_text_and_falls_back() {
    let tool = ToolDef {
        name: "read_file".into(),
        description: "read a file".into(),
        parameters: serde_json::json!({}),
    };
    for event in [
        StreamEvent::ToolCall(atomcode_kernel::tool::ToolCall {
            id: "call".into(),
            name: tool.name.clone(),
            arguments: "{}".into(),
        }),
        StreamEvent::ToolCallDelta {
            index: 0,
            id: None,
            name: None,
            arguments: "{".into(),
        },
    ] {
        let provider = Probe {
            replies: Mutex::new(VecDeque::from([
                Ok(vec![
                    StreamEvent::TextDelta("I will check the file first.".into()),
                    event,
                    StreamEvent::Done { truncated: false },
                ]),
                answer("fallback summary"),
            ])),
            ..Default::default()
        };
        let parent = ParentPromptContext {
            reasoning_effort: None,
            tools: Arc::new([tool.clone()]),
            replay: None,
        };
        let history = [
            Message::system("parent persona"),
            Message::user("first task"),
        ];
        let summary = summarize_span(
            &provider,
            &history[1..],
            Some(&history),
            None,
            Some(&parent),
        )
        .await
        .unwrap();
        assert!(summary.ends_with("fallback summary"), "{summary}");
        assert_eq!(
            &*provider.sent_tools.lock().unwrap(),
            &[vec![tool.name.clone()], vec![]]
        );
    }
}

/// A reasoning model that spends the whole output limit thinking.
fn thought_until_the_limit() -> Reply {
    Ok(vec![
        StreamEvent::Reasoning("weighing what to keep".into()),
        StreamEvent::Done { truncated: true },
    ])
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn thinking_that_runs_into_the_limit_gets_one_retry_with_more_room() {
    let provider = Probe {
        window: 512_000,
        replies: Mutex::new(VecDeque::from([thought_until_the_limit()])),
        ..Default::default()
    };
    let summary = summarize_span(&provider, &[Message::user("design")], None, None, None)
        .await
        .unwrap();
    assert!(summary.ends_with("summary-2"));
    assert_eq!(
        *provider.sent_max_tokens.lock().unwrap(),
        [Some(MAX_SUMMARY_TOKENS), Some(64_000)],
        "the small cap first, then an eighth of the window"
    );
    let sent = provider.sent.lock().unwrap();
    assert_eq!(sent[0], sent[1], "the same window is asked again");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_refused_larger_limit_reports_the_thinking_that_ran_out() {
    let provider = Probe {
        window: 512_000,
        replies: Mutex::new(VecDeque::from([
            thought_until_the_limit(),
            Err(ProviderError {
                http_status: Some(400),
                ..failure("invalid_request_error", false)
            }),
        ])),
        ..Default::default()
    };
    let error = summarize_span(&provider, &[Message::user("design")], None, None, None)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        SummaryError::Incomplete(IncompleteReason::ReasoningTruncated)
    ));
    assert_eq!(
        error.diagnostic(),
        atomcode_kernel::message::CompactionDiagnostic::SummaryIncomplete
    );
    assert_eq!(provider.sent.lock().unwrap().len(), 2, "no further retries");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn only_a_truncation_after_thinking_is_retried_larger() {
    // Text alone running into the limit is a runaway summary, not thinking.
    let provider = Probe {
        window: 512_000,
        replies: Mutex::new(VecDeque::from([Ok(vec![
            StreamEvent::TextDelta("partial".into()),
            StreamEvent::Done { truncated: true },
        ])])),
        ..Default::default()
    };
    let error = summarize_span(&provider, &[Message::user("design")], None, None, None)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        SummaryError::Incomplete(IncompleteReason::Truncated)
    ));
    assert_eq!(provider.sent.lock().unwrap().len(), 1);

    // A window whose eighth is no larger than the first cap has no room to add.
    let provider = Probe {
        window: 128_000,
        replies: Mutex::new(VecDeque::from([thought_until_the_limit()])),
        ..Default::default()
    };
    let error = summarize_span(&provider, &[Message::user("design")], None, None, None)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        SummaryError::Incomplete(IncompleteReason::ReasoningTruncated)
    ));
    assert_eq!(provider.sent.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_finished_reply_with_only_thinking_is_an_empty_body() {
    let provider = Probe {
        window: 512_000,
        replies: Mutex::new(VecDeque::from([Ok(vec![
            StreamEvent::Reasoning("thought".into()),
            StreamEvent::Done { truncated: false },
        ])])),
        ..Default::default()
    };
    let error = summarize_span(&provider, &[Message::user("design")], None, None, None)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        SummaryError::Incomplete(IncompleteReason::EmptyBody)
    ));
    assert_eq!(provider.sent.lock().unwrap().len(), 1);
}

/// A replay is only found in the cache under the thinking settings it was sent
/// with, so it keeps them; a transcript shares no cache, and thinks least.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_replay_thinks_as_the_conversation_does_and_a_transcript_least() {
    for effort in [Some(ReasoningEffort::Max), None] {
        let provider = Probe {
            efforts: vec!["max".into(), "low".into(), "high".into()],
            replies: Mutex::new(VecDeque::from([
                Err(failure("unauthorized", false)),
                answer("recovered summary"),
            ])),
            ..Default::default()
        };
        let parent = ParentPromptContext {
            tools: Arc::new([]),
            reasoning_effort: effort,
            replay: None,
        };
        let span = vec![Message::user("q")];
        summarize_span(&provider, &span, Some(&span), None, Some(&parent))
            .await
            .unwrap();
        assert_eq!(
            *provider.sent_thinking.lock().unwrap(),
            [(false, effort), (true, Some(ReasoningEffort::Low))]
        );
    }
}

/// What a replay may write: the conversation's own limit where the window has
/// room for it beside the history, the small one where it does not.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_replay_has_the_conversations_room_to_think_in() {
    for (max_output, history, expected) in [
        (Some(64_000), 4, 64_000),
        (None, 4, MAX_SUMMARY_TOKENS),
        // Never less than a summary needs, nor more than an eighth of the window.
        (Some(1_000), 4, MAX_SUMMARY_TOKENS),
        (Some(600_000), 4, 125_000),
        // The history leaves room for the small limit only.
        (Some(64_000), 820_000 * 4, MAX_SUMMARY_TOKENS),
    ] {
        let provider = Probe {
            window: 1_000_000,
            max_output,
            ..Default::default()
        };
        let parent = ParentPromptContext {
            tools: Arc::new([]),
            reasoning_effort: None,
            replay: None,
        };
        let span = vec![Message::user("x".repeat(history))];
        summarize_span(&provider, &span, Some(&span), None, Some(&parent))
            .await
            .unwrap();
        assert_eq!(
            *provider.sent_max_tokens.lock().unwrap(),
            [Some(expected)],
            "{max_output:?} beside {history} bytes"
        );
    }
}

/// Thinking that used up the limit, shown or not, is given more room on the same
/// cached prefix before the history is paid for again as a transcript.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_replay_that_ran_out_of_room_thinking_is_asked_again_with_more() {
    let hidden = Ok(vec![
        StreamEvent::ReasoningSignature {
            opaque: "sig".into(),
            provider: "anthropic".into(),
        },
        StreamEvent::TextDelta("partial".into()),
        StreamEvent::Done { truncated: true },
    ]);
    let nothing_shown = Ok(vec![StreamEvent::Done { truncated: true }]);
    for reply in [thought_until_the_limit(), hidden, nothing_shown] {
        let provider = Probe {
            window: 1_000_000,
            max_output: Some(32_000),
            replies: Mutex::new(VecDeque::from([reply, answer("the summary")])),
            ..Default::default()
        };
        let parent = ParentPromptContext {
            tools: Arc::new([]),
            reasoning_effort: Some(ReasoningEffort::High),
            replay: None,
        };
        let span = vec![Message::system("persona"), Message::user("q")];
        let body = summarize_span(&provider, &span, Some(&span), None, Some(&parent))
            .await
            .unwrap();
        assert!(body.contains("the summary"));
        let sent = provider.sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], sent[1], "the cached prefix is replayed");
        assert_eq!(
            *provider.sent_max_tokens.lock().unwrap(),
            [Some(32_000), Some(125_000)]
        );
        assert_eq!(
            *provider.sent_thinking.lock().unwrap(),
            [(false, Some(ReasoningEffort::High)); 2]
        );
    }
}
