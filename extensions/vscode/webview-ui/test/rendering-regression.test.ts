import { normalizeReasoningOrder } from '../src/state/blocks';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { marked } from 'marked';
import {
  classifyArtifactRenderKind,
  normalizeCodeArtifactContent,
  normalizeMarkdownArtifactContent,
  shouldRenderArtifactChrome,
} from '../src/components/artifactRendering';
import { renderCodeBlockHtml } from '../src/components/codeBlockRendering';
import { parseDiff } from '../src/components/DiffView';
import { groupTurnBlocks } from '../src/components/turnGrouping';
import { groupDisplayTurns } from '../src/components/displayTurns';
import { markdownToHtml } from '../src/components/Markdown';
import { prepareMarkdownForRender, repairStreamingMarkdown } from '../src/components/streamingMarkdown';
import {
  openFileMessageFromVscodeUri,
  parseVscodeFileUri,
} from '../src/components/vscodeFileLinks';
import { createTranslator } from '../src/i18n';
import { formatToolDuration } from '../src/utils/format';
import { rateLimitText } from '../src/utils/rateLimit';
import { shouldShowIdleNotice } from '../src/utils/streamStatus';

/** Windows checkouts are CRLF; the source-text assertions below are written against LF. */
const readSource = (path: string) => readFileSync(path, 'utf8').replace(/\r\n/g, '\n');

declare const require: {
  (id: string): typeof import('../src/state/reducer');
};

(globalThis as unknown as { document: { body: { dataset: { viewMode: string } } } }).document = {
  body: { dataset: { viewMode: 'sidebar' } },
};

const { chatReducer, initialState } = require('../src/state/reducer');

function renderMarkdownForTest(markdown: string): string {
  return marked.parse(markdown, { async: false }) as string;
}

function startAssistantState() {
  return chatReducer({
    ...initialState,
    messages: [],
    queuedMessages: [],
  }, { type: 'START_GENERATION' });
}

function testLogoutRequiresSetupOnlyForLoginDependentProvider() {
  const provider = (name: string, requiresLogin: boolean) => ({
    name,
    type: 'openai',
    model: 'model',
    has_api_key: false,
    requires_login: requiresLogin,
    is_default: true,
    context_window: 128_000,
    skip_tls_verify: false,
  });
  const signedOut = {
    logged_in: false,
    expired: false,
    auth_path: '/tmp/auth.toml',
    user: null,
  };

  let state = chatReducer(initialState, {
    type: 'SET_PROVIDERS',
    providers: [provider('custom', false)],
    defaultProvider: 'custom',
  });
  state = chatReducer(state, { type: 'SET_AUTH', auth: signedOut });
  assert.equal(state.setupRequired, false);

  state = chatReducer(state, {
    type: 'SET_PROVIDERS',
    providers: [provider('gateway', true)],
    defaultProvider: 'gateway',
  });
  assert.equal(state.setupRequired, true);
}

function testToolDurationFormattingUsesMillisecondsBelowOneSecond() {
  assert.equal(formatToolDuration(0), '1ms');
  assert.equal(formatToolDuration(1), '1ms');
  assert.equal(formatToolDuration(99), '99ms');
  assert.equal(formatToolDuration(999), '999ms');
  assert.equal(formatToolDuration(1000), '1.0s');
  assert.equal(formatToolDuration(1234), '1.2s');
}

function testWarningAddsStatusBlockToStreamingAssistantMessage() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_TEXT', content: 'hello\n' });
  state = chatReducer(state, { type: 'STREAM_WARNING', message: 'network is slow' });

  const message = state.messages[0];
  assert.deepEqual(message.blocks?.map((block) => block.type), ['text', 'status']);
  assert.equal(message.blocks?.[1].type === 'status' ? message.blocks[1].status.kind : undefined, 'warning');
  assert.equal(message.blocks?.[1].type === 'status' ? message.blocks[1].status.message : undefined, 'network is slow');
}

function testRateLimitedStatusBlockIsUpdatedInPlace() {
  let state = startAssistantState();
  state = chatReducer(state, {
    type: 'STREAM_RATE_LIMITED',
    notice: { resetAtDisplay: '', resetLabel: '', secsUntilReset: 3, autoResuming: true },
  });
  state = chatReducer(state, {
    type: 'STREAM_RATE_LIMITED',
    notice: { resetAtDisplay: '', resetLabel: '', secsUntilReset: 1, autoResuming: true },
  });

  const message = state.messages[0];
  assert.deepEqual(message.blocks?.map((block) => block.type), ['status']);
  assert.equal(message.blocks?.[0].type === 'status' ? message.blocks[0].status.kind : undefined, 'rate_limited');
  assert.equal(message.blocks?.[0].type === 'status' ? message.blocks[0].status.rateLimit?.secsUntilReset : undefined, 1);
}

function testRateLimitTextSaysWhetherTheTurnResumesByItself() {
  const zh = createTranslator('zh-CN');
  const none = { resetAtDisplay: '', resetLabel: '' };
  assert.equal(rateLimitText({ ...none, secsUntilReset: 12, autoResuming: true }, zh), '触发限流，12 秒后重试…');
  assert.equal(rateLimitText({ ...none, autoResuming: true }, zh), '触发限流，稍后自动重试…');
  assert.equal(
    rateLimitText({ resetAtDisplay: '18:09', resetLabel: '当前窗口结束即重置额度（每 5 小时一个窗口）', secsUntilReset: 7200, autoResuming: false }, zh),
    '5 小时窗口已用尽 · 约 18:09 恢复',
  );
  // An external model's 429 is not a plan quota: show its own reason, claim no window.
  assert.equal(
    rateLimitText({ ...none, secsUntilReset: 90, autoResuming: false, serverMessage: ' 余额不足 ' }, zh),
    '触发限流，已暂停 · 余额不足 · 约 1m 后恢复',
  );
}

function testDoneMarksRunningToolsIncompleteWithoutResult() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'TOOL_START', id: 'tool-1', name: 'read', args: '{"path":"file.ts"}' });
  state = chatReducer(state, { type: 'GENERATION_DONE', usage: {} });

  const tool = state.messages[0].toolCalls?.[0];
  assert.equal(tool?.status, 'incomplete');
  assert.equal(state.messages[0].blocks?.[0].type === 'tool' ? state.messages[0].blocks[0].tool.status : undefined, 'incomplete');
}

// Issue #1561: a rate_limited terminal must read as "progress preserved, resumable" (the
// kernel keeps the partial content) — NOT the old "The turn ended before completion" wording
// that made users think progress was lost. Covers the replay path (mergeTerminalIntoHistory).
function testRateLimitedTerminalShowsPreservedResumableMessage() {
  const state = chatReducer(
    { ...initialState, messages: [], queuedMessages: [], locale: 'en' },
    {
      type: 'LOAD_SESSION_MESSAGES',
      messages: [
        { role: 'user', content: 'do a long task' },
        { role: 'assistant', content: 'partial progress so far' },
      ],
      terminal: { type: 'done', stopReason: 'rate_limited' },
    },
  );
  const dump = JSON.stringify(state.messages);
  assert.ok(
    dump.includes('preserved') && dump.includes('continue'),
    `rate_limited terminal must say progress preserved + resumable: ${dump}`,
  );
  assert.ok(
    !dump.includes('ended before completion'),
    `must not use the old data-loss wording: ${dump}`,
  );
}

function testResumeStreamingReplayIsIdempotent() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_TEXT', content: 'already streamed' });
  state = chatReducer(state, { type: 'RESUME_STREAMING' });

  assert.equal(
    state.messages.filter((message) => message.role === 'assistant' && message.streaming).length,
    1,
    'replaying resumeStreaming must not append a second live assistant bubble',
  );
}

function testToolBatchReplayUpsertsCallsById() {
  let state = startAssistantState();
  const action = {
    type: 'TOOL_BATCH_START' as const,
    calls: [{ id: 'tool-1', name: 'read_file', args: '{"path":"a.ts"}' }],
  };
  state = chatReducer(state, action);
  state = chatReducer(state, action);

  assert.equal(state.messages[0].toolCalls?.length, 1);
  assert.equal(
    state.messages[0].blocks?.filter((block) => block.type === 'tool').length,
    1,
  );
}

function testErrorMarksRunningToolsError() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'TOOL_START', id: 'tool-1', name: 'read', args: '{"path":"file.ts"}' });
  state = chatReducer(state, { type: 'TOOL_PROGRESS', id: 'tool-1', progress: 'Searching' });
  state = chatReducer(state, { type: 'GENERATION_ERROR', message: 'stream closed' });
  state = chatReducer(state, { type: 'TOOL_PROGRESS', id: 'tool-1', progress: 'late search' });

  const tool = state.messages[0].toolCalls?.[0];
  assert.equal(tool?.status, 'error');
  assert.equal(tool?.output, 'stream closed');
  assert.equal(tool?.progress, undefined);
  assert.equal(state.messages[0].blocks?.[0].type === 'tool' ? state.messages[0].blocks[0].tool.status : undefined, 'error');
}

function testToolProgressReplacesLatestActivity() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'TOOL_START', id: 'review-1', name: 'code_review', args: '{}' });
  state = chatReducer(state, { type: 'TOOL_PROGRESS', id: 'review-1', progress: 'round 1 · thinking' });
  state = chatReducer(state, { type: 'TOOL_PROGRESS', id: 'review-1', progress: 'round 2 · read_file' });

  assert.equal(state.messages[0].toolCalls?.[0]?.progress, 'round 2 · read_file');
  state = chatReducer(state, { type: 'TOOL_RESULT', id: 'review-1', name: 'code_review', output: 'done', success: true, durationMs: 20 });
  state = chatReducer(state, { type: 'TOOL_PROGRESS', id: 'review-1', progress: 'late activity' });
  assert.equal(state.messages[0].toolCalls?.[0]?.progress, undefined);
}

function testPartialReviewResultIsMarkedIncomplete() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'TOOL_START', id: 'review-1', name: 'code_review', args: '{}' });
  state = chatReducer(state, {
    type: 'TOOL_RESULT',
    id: 'review-1',
    name: 'code_review',
    output: 'Code review incomplete (MaxRounds)',
    success: false,
    durationMs: 600_000,
  });

  assert.equal(state.messages[0].toolCalls?.[0]?.status, 'incomplete');
}

function testIdleNoticeAddsSingleStatusBlock() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'STREAM_IDLE_NOTICE', message: 'still waiting' });
  state = chatReducer(state, { type: 'STREAM_IDLE_NOTICE', message: 'still waiting again' });

  const message = state.messages[0];
  assert.deepEqual(message.blocks?.map((block) => block.type), ['status']);
  assert.equal(message.blocks?.[0].type === 'status' ? message.blocks[0].status.kind : undefined, 'idle');
  assert.equal(message.blocks?.[0].type === 'status' ? message.blocks[0].status.message : undefined, 'still waiting again');
}

function testIdleNoticePredicateRequiresGeneratingAndThreshold() {
  assert.equal(shouldShowIdleNotice({
    isGenerating: false,
    lastEventAt: 1_000,
    now: 16_000,
    thresholdMs: 15_000,
    alreadyShown: false,
  }), false);
  assert.equal(shouldShowIdleNotice({
    isGenerating: true,
    lastEventAt: 1_000,
    now: 15_999,
    thresholdMs: 15_000,
    alreadyShown: false,
  }), false);
  assert.equal(shouldShowIdleNotice({
    isGenerating: true,
    lastEventAt: 1_000,
    now: 16_000,
    thresholdMs: 15_000,
    alreadyShown: true,
  }), false);
  assert.equal(shouldShowIdleNotice({
    isGenerating: true,
    lastEventAt: 1_000,
    now: 16_000,
    thresholdMs: 15_000,
    alreadyShown: false,
  }), true);
}

function testStreamingBlocksPreserveTextArtifactTextOrder() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_TEXT', content: 'before\n' });
  state = chatReducer(state, { type: 'ARTIFACT_START', id: 'artifact-1', artifactType: 'code', language: 'ts', title: 'src/types.ts' });
  state = chatReducer(state, { type: 'ARTIFACT_CONTENT', id: 'artifact-1', content: 'export interface ArtifactData {}' });
  state = chatReducer(state, { type: 'ARTIFACT_END', id: 'artifact-1' });
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '\nafter' });

  const message = state.messages[0];
  assert.deepEqual(message.blocks?.map((block) => block.type), ['text', 'artifact', 'text']);
  assert.equal(message.blocks?.[0].type === 'text' ? message.blocks[0].content : undefined, 'before\n');
  assert.equal(message.blocks?.[1].type === 'artifact' ? message.blocks[1].artifact.content : undefined, 'export interface ArtifactData {}');
  assert.equal(message.blocks?.[2].type === 'text' ? message.blocks[2].content : undefined, '\nafter');
}

function testArtifactContentBeforeStartKeepsBlockPosition() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_TEXT', content: 'before\n' });
  state = chatReducer(state, { type: 'ARTIFACT_CONTENT', id: 'artifact-early', content: '+ first line' });
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '\nafter\n' });
  state = chatReducer(state, { type: 'ARTIFACT_START', id: 'artifact-early', artifactType: 'code', language: 'diff', title: 'changes.diff' });
  state = chatReducer(state, { type: 'ARTIFACT_END', id: 'artifact-early' });

  const message = state.messages[0];
  assert.deepEqual(message.blocks?.map((block) => block.type), ['text', 'artifact', 'text']);
  assert.equal(message.blocks?.[1].type === 'artifact' ? message.blocks[1].artifact.content : undefined, '+ first line');
  assert.equal(message.blocks?.[1].type === 'artifact' ? message.blocks[1].artifact.language : undefined, 'diff');
  assert.equal(message.blocks?.[1].type === 'artifact' ? message.blocks[1].artifact.status : undefined, 'complete');
}

function testArtifactContentRepeatedChunkIsPreservedAsDelta() {
  const content = [
    'typescript',
    'public async openInSidebar() {',
  ].join('\n');
  let state = startAssistantState();
  state = chatReducer(state, { type: 'ARTIFACT_START', id: 'artifact-snapshot', artifactType: 'code', language: 'text', title: 'text' });
  state = chatReducer(state, { type: 'ARTIFACT_CONTENT', id: 'artifact-snapshot', content });
  state = chatReducer(state, { type: 'ARTIFACT_CONTENT', id: 'artifact-snapshot', content });

  const message = state.messages[0];
  assert.equal(message.artifacts?.[0]?.content, content + content);
  assert.equal(message.blocks?.[0].type === 'artifact' ? message.blocks[0].artifact.content : undefined, content + content);
}

function testArtifactContentPrefixChunkIsPreservedAsDelta() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'ARTIFACT_START', id: 'artifact-prefix', artifactType: 'code', language: 'text', title: 'text' });
  state = chatReducer(state, { type: 'ARTIFACT_CONTENT', id: 'artifact-prefix', content: 'typescript\npublic async' });
  state = chatReducer(state, { type: 'ARTIFACT_CONTENT', id: 'artifact-prefix', content: 'typescript\npublic async openInSidebar() {' });

  const message = state.messages[0];
  assert.equal(message.artifacts?.[0]?.content, 'typescript\npublic asynctypescript\npublic async openInSidebar() {');
  assert.equal(message.blocks?.[0].type === 'artifact' ? message.blocks[0].artifact.content : undefined, 'typescript\npublic asynctypescript\npublic async openInSidebar() {');
}

function testArtifactContentChunkStartingWithExistingTextIsStillAppended() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'ARTIFACT_START', id: 'artifact-delta', artifactType: 'code', language: 'text', title: 'text' });
  state = chatReducer(state, { type: 'ARTIFACT_CONTENT', id: 'artifact-delta', content: 'go' });
  state = chatReducer(state, { type: 'ARTIFACT_CONTENT', id: 'artifact-delta', content: 'go test ./...' });

  const message = state.messages[0];
  assert.equal(message.artifacts?.[0]?.content, 'gogo test ./...');
  assert.equal(message.blocks?.[0].type === 'artifact' ? message.blocks[0].artifact.content : undefined, 'gogo test ./...');
}

function testCodeArtifactLanguageSentinelIsRemovedBeforeRendering() {
  const normalized = normalizeCodeArtifactContent([
    'typescript',
    'public async openInSidebar() {',
  ].join('\n'), 'text');

  assert.equal(normalized.language, 'typescript');
  assert.equal(normalized.content, 'public async openInSidebar() {');
  const html = renderCodeBlockHtml(normalized.content, normalized.language);
  assert.doesNotMatch(html, /<code[^>]*>typescript/);
  assert.match(html, /openInSidebar/);
}

function testTypedCodeArtifactDoesNotStripDifferentLanguageLookingCodeLine() {
  const normalized = normalizeCodeArtifactContent([
    'go',
    'if [ -f go.mod ]; then',
    '  go test ./...',
    'fi',
  ].join('\n'), 'bash');

  assert.equal(normalized.language, 'bash');
  assert.equal(normalized.content, [
    'go',
    'if [ -f go.mod ]; then',
    '  go test ./...',
    'fi',
  ].join('\n'));
}

function testPlainCodeFenceArtifactDoesNotRenderArtifactChrome() {
  assert.equal(shouldRenderArtifactChrome({
    id: 'artifact-inline-code',
    artifactType: 'code',
    language: 'text',
    title: 'text',
    content: 'typescript\npublic async openInSidebar() {',
    status: 'streaming',
  }), false);

  assert.equal(shouldRenderArtifactChrome({
    id: 'artifact-named-file',
    artifactType: 'code',
    language: 'ts',
    title: 'src/provider.ts',
    content: 'public async openInSidebar() {',
    status: 'streaming',
  }), true);

  assert.equal(shouldRenderArtifactChrome({
    id: 'artifact-dockerfile',
    artifactType: 'code',
    language: 'dockerfile',
    title: 'Dockerfile',
    content: 'FROM node:22',
    status: 'streaming',
  }), true);

  assert.equal(shouldRenderArtifactChrome({
    id: 'artifact-readme',
    artifactType: 'markdown',
    language: 'md',
    title: 'README',
    content: '# Project',
    status: 'streaming',
  }), true);
}

function testToolBlocksStayBetweenTextChunks() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_TEXT', content: 'before tool\n' });
  state = chatReducer(state, { type: 'TOOL_START', id: 'tool-1', name: 'read', args: '{"path":"file.ts"}' });
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '\nafter tool' });
  state = chatReducer(state, { type: 'TOOL_RESULT', id: 'tool-1', name: 'read', output: 'ok', success: true, durationMs: 12 });

  const message = state.messages[0];
  assert.deepEqual(message.blocks?.map((block) => block.type), ['text', 'tool', 'text']);
  assert.equal(message.blocks?.[1].type === 'tool' ? message.blocks[1].tool.status : undefined, 'done');
  assert.equal(message.blocks?.[1].type === 'tool' ? message.blocks[1].tool.output : undefined, 'ok');
}

function testPermissionRequestMarksMatchingToolWaitingAndAddsPermissionBlock() {
  let state = startAssistantState();
  state = chatReducer(state, {
    type: 'TOOL_START',
    id: 'call-1',
    name: 'write_file',
    args: '{"path":"README.md"}',
  });
  state = chatReducer(state, {
    type: 'PERMISSION_REQUEST',
    id: 'call-1',
    sessionId: 'session-1',
    toolName: 'write_file',
    reason: 'Modify workspace file',
    args: '{"path":"README.md"}',
    isDestructive: true,
  });

  const message = state.messages[0];
  assert.deepEqual(message.blocks?.map((block) => block.type), ['tool', 'permission']);
  assert.equal(message.toolCalls?.[0]?.status, 'waiting_approval');
  assert.equal(message.permissionRequest?.id, 'call-1');
  assert.equal(message.permissionRequest?.sessionId, 'session-1');
  assert.equal(message.permissionRequest?.reason, 'Modify workspace file');
}

function testConsecutivePermissionResponsesUpdateOriginalBlockOnly() {
  let state = startAssistantState();
  state = chatReducer(state, {
    type: 'TOOL_START',
    id: 'call-1',
    name: 'write_file',
    args: '{"path":"README.md"}',
  });
  state = chatReducer(state, {
    type: 'PERMISSION_REQUEST',
    id: 'call-1',
    sessionId: 'session-1',
    toolName: 'write_file',
    reason: 'Modify first file',
    args: '{"path":"README.md"}',
    isDestructive: true,
  });
  state = chatReducer(state, { type: 'PERMISSION_RESPOND', id: 'call-1', decision: 'allow' });
  state = chatReducer(state, {
    type: 'TOOL_START',
    id: 'call-2',
    name: 'write_file',
    args: '{"path":"CHANGELOG.md"}',
  });
  state = chatReducer(state, {
    type: 'PERMISSION_REQUEST',
    id: 'call-2',
    sessionId: 'session-1',
    toolName: 'write_file',
    reason: 'Modify second file',
    args: '{"path":"CHANGELOG.md"}',
    isDestructive: true,
  });
  state = chatReducer(state, { type: 'PERMISSION_RESPONSE_RESULT', id: 'call-1', success: true });

  const message = state.messages[0];
  const permissionBlocks = message.blocks?.filter((block) => block.type === 'permission') ?? [];
  assert.deepEqual(
    permissionBlocks.map((block) => block.type === 'permission' ? [block.request.id, block.request.status] : undefined),
    [['call-1', 'allowed'], ['call-2', 'pending']],
  );
  assert.equal(message.permissionRequest?.id, 'call-2');
  assert.equal(message.permissionRequest?.status, 'pending');
}

function testPermissionRespondStoresExplicitDecision() {
  let state = startAssistantState();
  state = chatReducer(state, {
    type: 'PERMISSION_REQUEST',
    id: 'call-1',
    sessionId: 'session-1',
    toolName: 'mcp__server__tool',
    reason: 'Run MCP tool',
    args: '{}',
    isDestructive: false,
  });
  state = chatReducer(state, { type: 'PERMISSION_RESPOND', id: 'call-1', decision: 'allow_persist' });

  const request = state.messages[0].permissionRequest;
  assert.equal(request?.status, 'submitting');
  assert.equal(request?.decision, 'allow_persist');
}

function testHistoryAttachedSelectionMessageDisplaysOnlyUserQuestion() {
  const rawMessage = [
    'The user has attached the following file(s)/selection(s) for context. The content is provided inline below — DO NOT use read_file to re-read them.',
    '',
    'File: provider.ts (lines 27-38)',
    '```typescript',
    'interface SessionRuntime {',
    '  eventBuffer: Array<{',
    "    type: 'userMessage' | 'text';",
    '  }>',
    '}',
    '```',
    '',
    'User question: 分析这段代码',
  ].join('\n');

  const state = chatReducer({
    ...initialState,
    messages: [],
    queuedMessages: [],
  }, {
    type: 'LOAD_SESSION_MESSAGES',
    messages: [{ role: 'user', content: rawMessage }],
  });

  assert.equal(state.messages[0].text, '分析这段代码');
  assert.equal(state.messages[0].contextFiles?.[0]?.fileName, 'provider.ts');
  assert.equal(state.messages[0].contextFiles?.[0]?.type, 'selection');
  assert.equal(state.messages[0].contextFiles?.[0]?.startLine, 27);
  assert.equal(state.messages[0].contextFiles?.[0]?.endLine, 38);
}

function testHistoryMissingImagePlaceholderIsPreserved() {
  const state = chatReducer({
    ...initialState,
    messages: [],
    queuedMessages: [],
  }, {
    type: 'LOAD_SESSION_MESSAGES',
    messages: [{
      role: 'user',
      content: '识别图片内容',
      images: [{ media_type: 'image/png', data: '', missing: true }],
    }],
  });

  assert.equal(state.messages[0].text, '识别图片内容');
  assert.equal(state.messages[0].images?.[0]?.missing, true);
}

function testHistoryRawVisionPreprocessTextDisplaysOriginalUserInput() {
  // A session keeps the marker in the language that wrote it.
  for (const marker of [
    '[图片内容（由 AtomGit-Qwen-Qwen3-VL-8B-Instruct 识别）]\n这是一张应用程序图标。',
    '[图片识别失败]',
    '[what is in the picture, read by AtomGit-Qwen-Qwen3-VL-8B-Instruct]\nAn application icon.',
    '[the picture could not be read]',
  ]) {
    const state = chatReducer({
      ...initialState,
      messages: [],
      queuedMessages: [],
    }, {
      type: 'LOAD_SESSION_MESSAGES',
      messages: [{ role: 'user', content: `识别图片内容\n\n${marker}` }],
    });

    assert.equal(state.messages[0].text, '识别图片内容', marker);
    assert.equal(state.messages[0].images?.[0]?.missing, true, marker);
  }
}

function testHistorySyntheticUserMessagesAreHidden() {
  const state = chatReducer({
    ...initialState,
    messages: [],
    queuedMessages: [],
  }, {
    type: 'LOAD_SESSION_MESSAGES',
    messages: [
      { role: 'user', content: 'real prompt' },
      { role: 'user', content: 'You made code edits but have not verified them.', synthetic: true },
      { role: 'assistant', content: 'reply' },
    ],
  });

  assert.deepEqual(state.messages.map((msg) => [msg.role, msg.text]), [
    ['user', 'real prompt'],
    ['assistant', 'reply'],
  ]);
}

function testAnswerBoundaries() {
  let live = chatReducer(initialState, { type: 'START_GENERATION' });
  live = chatReducer(live, { type: 'APPEND_TEXT', content: '正在读取文件。' });
  live = chatReducer(live, { type: 'TOOL_START', id: 't', name: 'read', args: '{}' });
  live = chatReducer(live, { type: 'TOOL_RESULT', id: 't', name: 'read', success: true, output: 'ok', durationMs: 1 });
  live = chatReducer(live, { type: 'APPEND_TEXT', content: '最终回答。' });
  live = chatReducer(live, { type: 'GENERATION_DONE' });
  const grouped = groupTurnBlocks(live.messages);
  assert.deepEqual(grouped.answerTextParts, ['最终回答。']);
  assert.deepEqual(grouped.processBlocks.map(({ block }) => block.type), ['text', 'tool']);

  const call = { id: 't', name: 'read', arguments: '{}' };
  const history = chatReducer(initialState, { type: 'LOAD_SESSION_MESSAGES', messages: [
    { role: 'assistant', content: '正在读取文件。', tool_calls: [call] },
    { role: 'assistant', content: '最终回答。' },
  ] });
  assert.deepEqual(groupTurnBlocks(history.messages).answerTextParts, grouped.answerTextParts);

  const correction = chatReducer(initialState, { type: 'LOAD_SESSION_MESSAGES', messages: [
    { role: 'assistant', content: '测试全过。' },
    { role: 'user', content: '[SYNTAX CHECK: error]', synthetic: true },
    { role: 'assistant', content: '更正，编译失败。' },
  ] });
  assert.deepEqual(groupTurnBlocks(correction.messages).answerTextParts, ['更正，编译失败。']);

  const unconfirmed = chatReducer(initialState, { type: 'LOAD_SESSION_MESSAGES', messages: [
    { role: 'assistant', content: '总结' },
    { role: 'assistant', content: '', internal_origin: 'verify_cadence', tool_calls: [call] },
    { role: 'tool', content: 'exit code 1' },
    { role: 'assistant', content: '验证失败' },
  ] });
  assert.deepEqual(groupTurnBlocks(unconfirmed.messages).answerTextParts, ['验证失败']);

  for (const [origin, success] of [[undefined, true], ['verify_cadence', false],
    ['verify_cadence', undefined], ['verify_cadence', true]] as const) {
    const state = chatReducer(initialState, { type: 'LOAD_SESSION_MESSAGES', messages: [
      { role: 'assistant', content: '阶段进度' },
      { role: 'assistant', content: '总结' },
      { role: 'assistant', content: '', internal_origin: origin, tool_calls: [call] },
      ...(success === undefined ? [] : [{ role: 'tool', content: '',
        tool_result: { call_id: 't', success, summary: '', line_count: 0 } }]),
      { role: 'assistant', content: '后续结果' },
    ] });
    if (success === false) assert.equal(state.messages[2].toolCalls?.[0].status, 'error');
    assert.deepEqual(groupTurnBlocks(state.messages).answerTextParts,
      origin && success ? ['总结', '后续结果'] : ['后续结果']);
  }
}

function testHistoryVerifyCadenceAssistantMessagesAreHidden() {
  const state = chatReducer({
    ...initialState,
    messages: [],
    queuedMessages: [],
  }, {
    type: 'LOAD_SESSION_MESSAGES',
    messages: [
      { role: 'user', content: 'create f.txt' },
      { role: 'assistant', content: '', tool_calls: [{ id: 'w1', name: 'write_file', arguments: '{}' }] },
      { role: 'tool', content: 'ok', tool_result: { call_id: 'w1', success: true, summary: 'ok', line_count: 1 } },
      { role: 'user', content: 'You made code edits but have not verified them.', synthetic: true },
      { role: 'assistant', content: 'No verification is needed.', internal_origin: 'verify_cadence' },
      { role: 'user', content: 'what model are you' },
      { role: 'assistant', content: 'I am AtomCode.' },
    ],
  });

  assert.deepEqual(state.messages.map((msg) => [msg.role, msg.text]), [
    ['user', 'create f.txt'],
    ['assistant', ''],
    ['user', 'what model are you'],
    ['assistant', 'I am AtomCode.'],
  ]);
}

function testHistoryVerifyCadenceCamelCaseAssistantMessagesAreHidden() {
  const state = chatReducer({
    ...initialState,
    messages: [],
    queuedMessages: [],
  }, {
    type: 'LOAD_SESSION_MESSAGES',
    messages: [
      { role: 'user', content: 'create f.txt' },
      { role: 'assistant', content: 'No verification is needed.', internalOrigin: 'verify_cadence' },
      { role: 'assistant', content: 'I am AtomCode.' },
    ],
  });

  assert.deepEqual(state.messages.map((msg) => [msg.role, msg.text]), [
    ['user', 'create f.txt'],
    ['assistant', 'I am AtomCode.'],
  ]);
}

function testHistoryVerifyCadenceAssistantWithToolCallsIsVisible() {
  const state = chatReducer({
    ...initialState,
    messages: [],
    queuedMessages: [],
  }, {
    type: 'LOAD_SESSION_MESSAGES',
    messages: [
      {
        role: 'assistant',
        content: 'Running verification',
        internal_origin: 'verify_cadence',
        tool_calls: [{ id: 'b1', name: 'bash', arguments: '{"command":"true"}' }],
      },
    ],
  });

  assert.deepEqual(state.messages.map((msg) => [msg.role, msg.text, msg.toolCalls?.length ?? 0]), [
    ['assistant', 'Running verification', 1],
  ]);
}

function testHistoryLegacyInternalUserMessagesAreHidden() {
  const state = chatReducer({
    ...initialState,
    messages: [],
    queuedMessages: [],
  }, {
    type: 'LOAD_SESSION_MESSAGES',
    messages: [
      { role: 'user', content: 'real prompt' },
      { role: 'user', content: 'You made code edits but have not verified them. Run a fast check (`cargo check`).' },
      { role: 'user', content: '<system-reminder>\nCurrent task list\n</system-reminder>' },
      { role: 'user', content: '[Auto-read from error: src/main.rs]\nfn main() {}' },
    ],
  });

  assert.deepEqual(state.messages.map((msg) => msg.text), ['real prompt']);
}

function testHistoryUserMessageStartingWithLegacyWordsIsVisible() {
  const state = chatReducer({
    ...initialState,
    messages: [],
    queuedMessages: [],
  }, {
    type: 'LOAD_SESSION_MESSAGES',
    messages: [
      { role: 'user', content: 'Output limit hit when running pytest; how do I debug it?' },
    ],
  });

  assert.deepEqual(state.messages.map((msg) => msg.text), [
    'Output limit hit when running pytest; how do I debug it?',
  ]);
}

function testTextArtifactWithMarkdownContentIsNotRenderedAsCodeArtifact() {
  const kind = classifyArtifactRenderKind({
    id: 'artifact-markdown',
    artifactType: 'text',
    language: 'text',
    content: [
      '输入:',
      '    diff --git a/foo b/foo',
      '',
      '旧版解析:',
      '    (ctx) diff --git a/foo b/foo',
      '',
      '新版解析:',
      '    (meta) diff --git a/foo b/foo',
    ].join('\n'),
    status: 'complete',
  });

  assert.equal(kind, 'markdown');
}

function testTextArtifactWithDiffContentIsStillRenderedAsDiff() {
  const kind = classifyArtifactRenderKind({
    id: 'artifact-diff',
    artifactType: 'text',
    language: 'text',
    content: [
      'diff',
      '- const oldValue = 1;',
      '+ const newValue = 1;',
    ].join('\n'),
    status: 'streaming',
  });

  assert.equal(kind, 'diff');
}

function testMarkdownArtifactLanguageSentinelBecomesFencedCodeBlock() {
  const normalized = normalizeMarkdownArtifactContent([
    'typescript',
    'eventBuffer: Array<{',
    "  type: 'userMessage' | 'text';",
    '  data: any;',
    '}>;',
    'typescript',
    'onArtifactStart: (id, artifactType) => {',
    '  return id;',
    '},',
  ].join('\n'));

  assert.match(normalized, /^```typescript\n/);
  assert.match(normalized, /\n```\n```typescript\n/);
  assert.doesNotMatch(normalized, /^typescript\n/);
}

function testMarkdownArtifactLanguageSentinelDoesNotSwallowFollowingProse() {
  const normalized = normalizeMarkdownArtifactContent([
    '修改点说明：',
    'typescript',
    'export interface ArtifactData {',
    '  id: string;',
    '}',
    '',
    '后续说明：',
    '这里应该继续作为 Markdown 正文。',
  ].join('\n'));

  assert.match(normalized, /修改点说明：\n```typescript\nexport interface ArtifactData \{/);
  assert.match(normalized, /\n```\n\n后续说明：/);
  assert.doesNotMatch(normalized, /```typescript[\s\S]*后续说明：[\s\S]*```/);
}

function testDiffLikeTypedCodeIsRenderedAsDiffRows() {
  const html = renderCodeBlockHtml(
    '+ export function chooseDesktopWorkspace(): Promise<WorkspaceActivationResult | null>',
    'ts',
  );

  assert.match(html, /class="[^"]*\bis-diff-like\b/);
  assert.match(html, /<span class="diff-code-gutter">\+<\/span>/);
  assert.match(html, /<span class="hljs-keyword">export<\/span>/);
  assert.doesNotMatch(html, /\+ <span class="hljs-keyword">export<\/span>/);
}

function testTextArtifactWithDiffSentinelIsRenderedAsDiffRows() {
  const html = renderCodeBlockHtml([
    'diff',
    '+ export interface ArtifactData {',
    '+   id: string;',
    '+ }',
  ].join('\n'), 'text');

  assert.match(html, /class="[^"]*\bis-diff-like\b/);
  assert.match(html, /<span class="diff-code-line diff-code-add">/);
  assert.match(html, /<span class="diff-code-gutter">\+<\/span>/);
  assert.doesNotMatch(html, /<span class="diff-code-content">diff<\/span>/);
}

function testRepeatedDiffSentinelsDuringStreamingStayDiffRendered() {
  const html = renderCodeBlockHtml([
    'diff',
    '- const oldValue = 1;',
    '+ const newValue = 1;',
    'diff',
    '- const oldName = 2;',
    '+ const newName = 2;',
  ].join('\n'), 'text');

  assert.match(html, /class="[^"]*\bis-diff-like\b/);
  assert.equal((html.match(/diff-code-del/g) ?? []).length, 2);
  assert.equal((html.match(/diff-code-add/g) ?? []).length, 2);
  assert.doesNotMatch(html, /<span class="diff-code-content">diff<\/span>/);
}

function testDiffBlankLinesAreClassedForCompactSpacing() {
  const html = renderCodeBlockHtml([
    '+ .code-block-wrapper {',
    '',
    '+   margin: 8px 0;',
  ].join('\n'), 'diff');

  assert.match(html, /class="diff-code-line diff-code-empty diff-code-ctx"/);
}

function testDiffRowsDoNotInsertPreformattedTextNodeSeparators() {
  const html = renderCodeBlockHtml([
    '+ first line',
    '+ second line',
  ].join('\n'), 'diff');

  assert.doesNotMatch(html, /<\/span>\n<span class="diff-code-line/);
  assert.match(html, /<\/span><span class="diff-code-line/);
}

function testArtifactStartDoesNotClearEarlierContent() {
  const base = {
    ...initialState,
    messages: [{
      id: 'assistant-1',
      role: 'assistant' as const,
      text: '',
      streaming: true,
      timestamp: 1,
    }],
  };

  const withContent = chatReducer(base, {
    type: 'ARTIFACT_CONTENT',
    id: 'artifact-1',
    content: '+ export function chooseDesktopWorkspace()',
  });
  const withMetadata = chatReducer(withContent, {
    type: 'ARTIFACT_START',
    id: 'artifact-1',
    artifactType: 'code',
    language: 'ts',
    title: 'src/api/desktopWorkspaceRuntime.ts',
  });

  const artifact = withMetadata.messages[0].artifacts?.[0];
  assert.equal(artifact?.content, '+ export function chooseDesktopWorkspace()');
  assert.equal(artifact?.language, 'ts');
  assert.equal(artifact?.title, 'src/api/desktopWorkspaceRuntime.ts');
}

function testUnifiedDiffMetadataIsNotTreatedAsChangedCode() {
  const lines = parseDiff([
    'diff --git a/src/file.ts b/src/file.ts',
    'index 1111111..2222222 100644',
    '--- a/src/file.ts',
    '+++ b/src/file.ts',
    '@@ -1,1 +1,1 @@',
    '-oldValue',
    '+newValue',
  ].join('\n'));

  assert.equal(lines[0].type, 'meta');
  assert.equal(lines[2].type, 'meta');
  assert.equal(lines[3].type, 'meta');
  assert.equal(lines[4].type, 'hunk');
  assert.equal(lines[5].type, 'del');
  assert.equal(lines[6].type, 'add');
}

function testDiffViewDropsDiffLanguageSentinel() {
  const lines = parseDiff([
    'diff',
    '@@ -1,1 +1,1 @@',
    '-oldValue',
    '+newValue',
  ].join('\n'));

  assert.equal(lines[0].type, 'hunk');
  assert.equal(lines[0].text, '@@ -1,1 +1,1 @@');
  assert.equal(lines.length, 3);
}

function testDiffSingleLineCssLetsBackgroundFillTheBlock() {
  const css = readSource(join(process.cwd(), 'webview-ui/src/styles/messages.css'));

  assert.match(css, /\.code-block-wrapper\.is-diff-like\.is-single-line pre\s*\{[^}]*min-height:\s*0;/s);
  assert.match(css, /\.diff-code-line\s*\{[^}]*padding:\s*3px 36px 3px 0;/s);
  assert.match(css, /\.diff-code-gutter\s*\{[^}]*display:\s*flex;/s);
  assert.match(css, /\.diff-code-content\s*\{[^}]*display:\s*block;/s);
  assert.match(css, /\.diff-code-empty\s*\{[^}]*padding-top:\s*0;/s);
  assert.match(css, /\.diff-code-empty\s*\{[^}]*padding-bottom:\s*0;/s);
}

function testUserMessageContainerDoesNotForceMarkdownPreWrap() {
  const css = readSource(join(process.cwd(), 'webview-ui/src/styles/messages.css'));

  assert.match(css, /\.user-message-bubble\s*\{[^}]*white-space:\s*normal;/s);
  assert.match(css, /\.user-message-text\s*\{[^}]*white-space:\s*normal;/s);
}

function testUserMessageRendersPlainTextInsteadOfMarkdown() {
  const source = readSource(join(process.cwd(), 'webview-ui/src/components/UserMessage.tsx'));

  assert.doesNotMatch(source, /import\s+\{\s*Markdown\s*\}/);
  assert.doesNotMatch(source, /<Markdown\s+content=\{message\.text\}/);
  assert.match(source, /className="user-message-plain-text"/);
  // When no search query is active, the raw message text is rendered as-is
  // (search highlights are injected only when a query is present).
  assert.match(source, /: message\.text\}/);
}

function testUserPlainTextCssPreservesLiteralInput() {
  const css = readSource(join(process.cwd(), 'webview-ui/src/styles/messages.css'));

  assert.match(css, /\.user-message-plain-text\s*\{[^}]*white-space:\s*pre-wrap;/s);
  assert.match(css, /\.user-message-plain-text\s*\{[^}]*overflow-wrap:\s*anywhere;/s);
}

function testInlineArtifactCodeKeepsCodeBlockBorder() {
  const css = readSource(join(process.cwd(), 'webview-ui/src/styles/messages.css'));

  assert.doesNotMatch(css, /(^|\n)\.artifact-code-render \.code-block-wrapper pre\s*\{[^}]*border:\s*none;/s);
  assert.match(css, /\.artifact-block \.artifact-code-render \.code-block-wrapper pre\s*\{[^}]*border:\s*none;/s);
}

function testPreCodeDoesNotUseInlineCodePillStyling() {
  const css = readSource(join(process.cwd(), 'webview-ui/src/styles/messages.css'));

  assert.match(css, /\.markdown-root pre code\s*\{[^}]*background:\s*transparent;/s);
  assert.match(css, /\.markdown-root pre code\s*\{[^}]*border-radius:\s*0;/s);
  assert.match(css, /\.markdown-root pre code\s*\{[^}]*padding:\s*0;/s);
}

function testMissingUserImagePlaceholderHasStableThumbnailSizing() {
  const css = readSource(join(process.cwd(), 'webview-ui/src/styles/messages.css'));

  assert.match(css, /\.user-message-image-placeholder\s*\{[^}]*width:\s*min\(180px,\s*100%\);/s);
  assert.match(css, /\.user-message-image-placeholder\s*\{[^}]*height:\s*120px;/s);
}

const previewImages = [
  { media_type: 'image/png', data: 'AAAA' },
  { media_type: 'image/jpeg', data: 'BBBB' },
];

function testImagePreviewOpenSetsIndexAndImages() {
  const state = chatReducer(initialState, {
    type: 'OPEN_IMAGE_PREVIEW',
    images: previewImages,
    index: 1,
  });

  assert.deepEqual(state.imagePreview, { images: previewImages, index: 1 });
}

function testImagePreviewCloseClearsState() {
  const opened = chatReducer(initialState, {
    type: 'OPEN_IMAGE_PREVIEW',
    images: previewImages,
    index: 0,
  });
  const closed = chatReducer(opened, { type: 'CLOSE_IMAGE_PREVIEW' });

  assert.equal(closed.imagePreview, null);
}

function testImagePreviewNextWrapsToFirst() {
  const opened = chatReducer(initialState, {
    type: 'OPEN_IMAGE_PREVIEW',
    images: previewImages,
    index: 1,
  });
  const next = chatReducer(opened, { type: 'IMAGE_PREVIEW_NEXT' });

  assert.equal(next.imagePreview?.index, 0);
}

function testImagePreviewPrevWrapsToLast() {
  const opened = chatReducer(initialState, {
    type: 'OPEN_IMAGE_PREVIEW',
    images: previewImages,
    index: 0,
  });
  const prev = chatReducer(opened, { type: 'IMAGE_PREVIEW_PREV' });

  assert.equal(prev.imagePreview?.index, 1);
}

function testImagePreviewNavigationIsNoopForSingleImage() {
  const opened = chatReducer(initialState, {
    type: 'OPEN_IMAGE_PREVIEW',
    images: [previewImages[0]],
    index: 0,
  });
  const next = chatReducer(opened, { type: 'IMAGE_PREVIEW_NEXT' });
  const prev = chatReducer(next, { type: 'IMAGE_PREVIEW_PREV' });

  assert.equal(next.imagePreview?.index, 0);
  assert.equal(prev.imagePreview?.index, 0);
}

function testImagePreviewNavigationIsNoopWhenClosed() {
  const next = chatReducer(initialState, { type: 'IMAGE_PREVIEW_NEXT' });
  const prev = chatReducer(initialState, { type: 'IMAGE_PREVIEW_PREV' });

  assert.equal(next.imagePreview, null);
  assert.equal(prev.imagePreview, null);
}

function testUserMessageImageIsClickableForPreview() {
  const messagesCss = readSource(join(process.cwd(), 'webview-ui/src/styles/messages.css'));
  const componentsCss = readSource(join(process.cwd(), 'webview-ui/src/styles/components.css'));

  assert.match(messagesCss, /\.user-message-image\s*\{[^}]*cursor:\s*zoom-in;/s);
  assert.match(componentsCss, /\.image-lightbox\s*\{[^}]*z-index:\s*200;/s);
  assert.match(componentsCss, /\.image-lightbox-stage\s*\{/);
}

function testUserMessageImagePreviewFiltersMissingImagesAndRecomputesIndex() {
  // Mixed [present, missing, present] — the lightbox must only navigate over
  // renderable entries, so NEXT/PREV never lands on the missing slot and
  // auto-closes the preview. Verified at the source level since reducer tests
  // can't exercise the UserMessage-side filtering.
  const source = readSource(join(process.cwd(), 'webview-ui/src/components/UserMessage.tsx'));

  // The OPEN dispatch filters to renderable images before computing the index.
  assert.match(source, /const renderable = \(message\.images \?\? \[\]\)\.filter\(/);
  assert.match(source, /\(i\) => !i\.missing && i\.data,/);
  assert.match(source, /images: renderable,/);
  assert.match(source, /index: clicked,/);
}

function testUserMessageImagePreviewUsesSharedImageDataUrlHelper() {
  const source = readSource(join(process.cwd(), 'webview-ui/src/components/UserMessage.tsx'));

  assert.match(source, /import \{ imageDataUrl \} from '\.\.\/utils\/format';/);
  // The inline data: URL template must be gone — the shared helper is used instead.
  assert.doesNotMatch(source, /src=\{\`data:\$\{img\.media_type\};base64,/);
  assert.match(source, /src=\{imageDataUrl\(img\)\}/);
}

function testPermissionCardStaysVisibleWhileDecisionIsSubmitting() {
  const source = readSource(join(process.cwd(), 'webview-ui/src/components/AssistantMessage.tsx'));

  assert.match(source, /block\.request\.status === 'pending' \|\| block\.request\.status === 'submitting'/);
}

function testPermissionCardOffersPersistentDecisionOptions() {
  const source = readSource(join(process.cwd(), 'webview-ui/src/components/PermissionRequest.tsx'));

  assert.match(source, /handleRespond\('always_allow'\)/);
  assert.match(source, /handleRespond\('allow_persist'\)/);
  assert.match(source, /request\.toolName\.startsWith\('mcp__'\)/);
}

function testStreamingMarkdownRepairsUnclosedCodeFence() {
  const repaired = repairStreamingMarkdown([
    '说明：',
    '```rust',
    'fn main() {',
    '  println!("hi");',
  ].join('\n'));

  assert.equal(repaired, [
    '说明：',
    '```rust',
    'fn main() {',
    '  println!("hi");',
    '```',
    '',
  ].join('\n'));
}

function testStreamingMarkdownLeavesClosedCodeFenceUnchanged() {
  const markdown = [
    '说明：',
    '```rust',
    'fn main() {}',
    '```',
    '后续正文',
  ].join('\n');

  assert.equal(repairStreamingMarkdown(markdown), markdown);
}

function testFinalMarkdownProtectsFenceInsideInlineCodeSpan() {
  const markdown = [
    '原本只检查 `text.starts_with("',
    '```',
    '")` 和 `text.trim() == "```"`，限制很大。',
  ].join('\n');
  const prepared = prepareMarkdownForRender(markdown, false);
  const html = renderMarkdownForTest(prepared);

  assert.doesNotMatch(html, /<pre><code>/);
  assert.match(html, /<code>text\.starts_with/);
  assert.match(html, /```/);
}

function testMarkdownRawHtmlIsEscapedInsteadOfDroppedBySanitizer() {
  const html = markdownToHtml('请输出一段 </script> 和 <script>alert(1)</script> 文本');

  assert.match(html, /&lt;\/script&gt;/);
  assert.match(html, /&lt;script&gt;alert\(1\)&lt;\/script&gt;/);
  assert.doesNotMatch(html, /<script>/);
}

function testVscodeFileUriParsingSupportsWindowsPosixAndPositions() {
  assert.deepEqual(
    parseVscodeFileUri('vscode://file/C:/Program%20Files/app/main.ts:42:8'),
    { path: 'C:/Program Files/app/main.ts', line: 42, column: 8 },
  );
  assert.deepEqual(
    parseVscodeFileUri('vscode://file/home/user/src/main.rs:7'),
    { path: '/home/user/src/main.rs', line: 7, column: undefined },
  );
}

function testVscodeFileUriParsingRejectsNonFileAndInvalidPositions() {
  assert.equal(parseVscodeFileUri('vscode://command/workbench.action.closeWindow'), null);
  assert.equal(parseVscodeFileUri('vscode://file/C:/work/main.ts:0'), null);
  assert.equal(parseVscodeFileUri('vscode://file/C:/bad%ZZ/main.ts:4'), null);
}

function testVscodeFileUriBuildsTheOpenFileHostMessage() {
  assert.deepEqual(
    openFileMessageFromVscodeUri('vscode://file/C:/work/main.ts:42:8'),
    {
      type: 'openFile',
      path: 'C:/work/main.ts',
      startLine: 42,
      startColumn: 8,
    },
  );
  assert.equal(
    openFileMessageFromVscodeUri('vscode://command/workbench.action.closeWindow'),
    null,
  );
}

function testMarkdownLinksBareAndExplicitVscodeFileUris() {
  const bare = markdownToHtml('位置：vscode://file/C:/work/src/main.ts:42。');
  assert.match(bare, /data-vscode-file-uri="vscode:\/\/file\/C:\/work\/src\/main\.ts:42"/);
  assert.match(bare, /<\/a>。/);

  const explicit = markdownToHtml('[打开文件](vscode://file/C:/work/src/main.ts:42:8)');
  assert.match(explicit, /href="#"/);
  assert.match(explicit, /data-vscode-file-uri="vscode:\/\/file\/C:\/work\/src\/main\.ts:42:8"/);

  const ordinary = markdownToHtml('[site](https://example.com "Example")');
  assert.match(ordinary, /href="https:\/\/example\.com"/);
  assert.match(ordinary, /title="Example"/);
}

function testMarkdownDoesNotLinkVscodeUrisInCodeOrOtherProtocols() {
  const inlineCode = markdownToHtml('`vscode://file/C:/work/main.ts:42`');
  assert.doesNotMatch(inlineCode, /data-vscode-file-uri/);

  const fencedCode = markdownToHtml('```\nvscode://file/C:/work/main.ts:42\n```');
  assert.doesNotMatch(fencedCode, /data-vscode-file-uri/);

  const command = markdownToHtml('vscode://command/workbench.action.closeWindow');
  assert.doesNotMatch(command, /<a /);
}

function testMarkdownTableDoesNotSwallowFollowingPlainText() {
  const markdown = [
    '| 示例（Pandoc） | 示例（Slidev） |',
    '|--|--|',
    '| image | image |',
    '后续内容',
  ].join('\n');
  const html = renderMarkdownForTest(prepareMarkdownForRender(markdown, false));

  assert.match(html, /<\/table>\s*<p>后续内容<\/p>/);
  assert.doesNotMatch(html, /<td>后续内容<\/td>/);
}

function testMarkdownTableWithSingleDashDelimiterDoesNotSwallowFollowingPlainText() {
  const markdown = [
    '| A | B |',
    '|-|-|',
    '| x | y |',
    '后续内容',
  ].join('\n');
  const html = renderMarkdownForTest(prepareMarkdownForRender(markdown, false));

  assert.match(html, /<\/table>\s*<p>后续内容<\/p>/);
  assert.doesNotMatch(html, /<td>后续内容<\/td>/);
}

function testMarkdownTableDoesNotSwallowFollowingFencedCode() {
  const markdown = [
    '| A | B |',
    '|--|--|',
    '| x | y |',
    '```ts',
    'const value = 1;',
    '```',
  ].join('\n');
  const html = renderMarkdownForTest(prepareMarkdownForRender(markdown, false));

  assert.match(html, /<\/table>\s*<pre><code class="language-ts">const value = 1;/);
  assert.doesNotMatch(html, /<td>```ts<\/td>/);
}

function testMarkdownTableRepairDoesNotChangeFencedCodeSamples() {
  const markdown = [
    '```markdown',
    '| A | B |',
    '|--|--|',
    '| x | y |',
    'plain',
    '```',
  ].join('\n');

  assert.equal(prepareMarkdownForRender(markdown, false), markdown);
}

function testMarkdownTableRepairDoesNotChangeHtmlBlocks() {
  const markdown = [
    '<div>',
    '| A | B |',
    '|--|--|',
    'plain',
    '</div>',
  ].join('\n');

  assert.equal(prepareMarkdownForRender(markdown, false), markdown);
}

function testMarkdownTableRepairKeepsMarkedOneColumnRows() {
  const markdown = [
    '| A |',
    '|--|',
    'plain',
  ].join('\n');
  const html = renderMarkdownForTest(prepareMarkdownForRender(markdown, false));

  assert.match(html, /<td>plain<\/td>/);
  assert.doesNotMatch(html, /<p>plain<\/p>/);
}

function testMarkdownTableWrapsWithColumnToggle() {
  const markdown = [
    '| 列一 | 列二 |',
    '|--|--|',
    '| 一段很长很长需要自动换行的单元格文字 | y |',
  ].join('\n');
  const html = markdownToHtml(markdown, false, {
    copy: 'Copy',
    expandTable: '展开表格列',
    collapseTable: '收起表格列',
  });

  assert.match(html, /<div class="md-table-wrap"><button type="button" class="md-table-toggle" data-action="toggle-table"/);
  assert.match(html, /<div class="md-table-scroll"><table>/);
  assert.match(html, /<\/table>\s*<\/div><\/div>/);
  const two = markdownToHtml(markdown + '\n\n' + markdown);
  assert.deepEqual(two.match(/data-table-index="\d+"/g), ['data-table-index="0"', 'data-table-index="1"']);
  assert.equal(two.match(/aria-expanded="false"/g)?.length, 2);
  assert.match(html, /data-expand-label="展开表格列"/);
  assert.match(html, /data-collapse-label="收起表格列"/);
}

function testGenerationDoneReloadsFinishedSessionHistory() {
  const source = readSource(join(process.cwd(), 'src/chat/provider.ts'));
  const onDone = source.match(/onDone:\s*\([^)]*\)\s*=>\s*\{[\s\S]*?\n\s*\},\n\s*onStopped:/)?.[0] ?? '';

  assert.match(onDone, /const doneSessionId = sessionId \|\| streamSessionId/);
  assert.match(onDone, /this\._reloadFinishedSessionHistory\(doneSessionId, streamGeneration\)/);
}

testDiffLikeTypedCodeIsRenderedAsDiffRows();
testTextArtifactWithDiffSentinelIsRenderedAsDiffRows();
testRepeatedDiffSentinelsDuringStreamingStayDiffRendered();
testDiffBlankLinesAreClassedForCompactSpacing();
testDiffRowsDoNotInsertPreformattedTextNodeSeparators();
testStreamingBlocksPreserveTextArtifactTextOrder();
testArtifactContentBeforeStartKeepsBlockPosition();
testArtifactContentRepeatedChunkIsPreservedAsDelta();
testArtifactContentPrefixChunkIsPreservedAsDelta();
testArtifactContentChunkStartingWithExistingTextIsStillAppended();
testCodeArtifactLanguageSentinelIsRemovedBeforeRendering();
testTypedCodeArtifactDoesNotStripDifferentLanguageLookingCodeLine();
testPlainCodeFenceArtifactDoesNotRenderArtifactChrome();
testToolBlocksStayBetweenTextChunks();
testPermissionRequestMarksMatchingToolWaitingAndAddsPermissionBlock();
testConsecutivePermissionResponsesUpdateOriginalBlockOnly();
testPermissionRespondStoresExplicitDecision();
testHistoryAttachedSelectionMessageDisplaysOnlyUserQuestion();
testHistoryMissingImagePlaceholderIsPreserved();
testHistoryRawVisionPreprocessTextDisplaysOriginalUserInput();
testHistorySyntheticUserMessagesAreHidden();
testAnswerBoundaries();
testHistoryVerifyCadenceAssistantMessagesAreHidden();
testHistoryVerifyCadenceCamelCaseAssistantMessagesAreHidden();
testHistoryVerifyCadenceAssistantWithToolCallsIsVisible();
testHistoryLegacyInternalUserMessagesAreHidden();
testHistoryUserMessageStartingWithLegacyWordsIsVisible();
testTextArtifactWithMarkdownContentIsNotRenderedAsCodeArtifact();
testTextArtifactWithDiffContentIsStillRenderedAsDiff();
testMarkdownArtifactLanguageSentinelBecomesFencedCodeBlock();
testMarkdownArtifactLanguageSentinelDoesNotSwallowFollowingProse();
testArtifactStartDoesNotClearEarlierContent();
testUnifiedDiffMetadataIsNotTreatedAsChangedCode();
testDiffViewDropsDiffLanguageSentinel();
testDiffSingleLineCssLetsBackgroundFillTheBlock();
testUserMessageContainerDoesNotForceMarkdownPreWrap();
testUserMessageRendersPlainTextInsteadOfMarkdown();
testUserPlainTextCssPreservesLiteralInput();
testInlineArtifactCodeKeepsCodeBlockBorder();
testPreCodeDoesNotUseInlineCodePillStyling();
testMissingUserImagePlaceholderHasStableThumbnailSizing();
testImagePreviewOpenSetsIndexAndImages();
testImagePreviewCloseClearsState();
testImagePreviewNextWrapsToFirst();
testImagePreviewPrevWrapsToLast();
testImagePreviewNavigationIsNoopForSingleImage();
testImagePreviewNavigationIsNoopWhenClosed();
testUserMessageImageIsClickableForPreview();
testUserMessageImagePreviewFiltersMissingImagesAndRecomputesIndex();
testUserMessageImagePreviewUsesSharedImageDataUrlHelper();
testPermissionCardStaysVisibleWhileDecisionIsSubmitting();
testPermissionCardOffersPersistentDecisionOptions();
testStreamingMarkdownRepairsUnclosedCodeFence();
testStreamingMarkdownLeavesClosedCodeFenceUnchanged();
testFinalMarkdownProtectsFenceInsideInlineCodeSpan();
testMarkdownRawHtmlIsEscapedInsteadOfDroppedBySanitizer();
testVscodeFileUriParsingSupportsWindowsPosixAndPositions();
testVscodeFileUriParsingRejectsNonFileAndInvalidPositions();
testVscodeFileUriBuildsTheOpenFileHostMessage();
testMarkdownLinksBareAndExplicitVscodeFileUris();
testMarkdownDoesNotLinkVscodeUrisInCodeOrOtherProtocols();
testMarkdownTableDoesNotSwallowFollowingPlainText();
testMarkdownTableWithSingleDashDelimiterDoesNotSwallowFollowingPlainText();
testMarkdownTableDoesNotSwallowFollowingFencedCode();
testMarkdownTableRepairDoesNotChangeFencedCodeSamples();
testMarkdownTableRepairDoesNotChangeHtmlBlocks();
testMarkdownTableRepairKeepsMarkedOneColumnRows();
testMarkdownTableWrapsWithColumnToggle();
testGenerationDoneReloadsFinishedSessionHistory();
testLogoutRequiresSetupOnlyForLoginDependentProvider();
testToolDurationFormattingUsesMillisecondsBelowOneSecond();
testWarningAddsStatusBlockToStreamingAssistantMessage();
testRateLimitedStatusBlockIsUpdatedInPlace();
testRateLimitTextSaysWhetherTheTurnResumesByItself();
testDoneMarksRunningToolsIncompleteWithoutResult();
testRateLimitedTerminalShowsPreservedResumableMessage();
testResumeStreamingReplayIsIdempotent();
testToolBatchReplayUpsertsCallsById();
testErrorMarksRunningToolsError();
testToolProgressReplacesLatestActivity();
testPartialReviewResultIsMarkedIncomplete();
testIdleNoticeAddsSingleStatusBlock();
testIdleNoticePredicateRequiresGeneratingAndThreshold();


function testLateApprovalResultCannotApproveAReusedProviderCall() {
  let state = startAssistantState();
  const request = {type:'PERMISSION_REQUEST' as const,id:'reused',sessionId:'session',toolName:'mcp__browser-use__browser_click',reason:'Approve',args:'{}',isDestructive:true};
  state = chatReducer(state, {...request,approvalId:'old'});
  state = chatReducer(state, {...request,approvalId:'new'});
  state = chatReducer(state, {type:'PERMISSION_RESPONSE_RESULT',id:'reused',approvalId:'old',success:true});
  assert.equal(state.messages[0].permissionRequest?.approvalId,'new');
  assert.equal(state.messages[0].permissionRequest?.status,'pending');
  state = chatReducer(state, {type:'PERMISSION_RESPOND',id:'reused',approvalId:'new',decision:'allow'});
  state = chatReducer(state, {type:'PERMISSION_RESPONSE_RESULT',id:'reused',approvalId:'new',success:true});
  assert.equal(state.messages[0].permissionRequest?.status,'allowed');
}
testLateApprovalResultCannotApproveAReusedProviderCall();

function testUnanswerablePermissionStaysClosed() {
  const requested = chatReducer(startAssistantState(), {
    type: 'PERMISSION_REQUEST', id: 'call', approvalId: 'token', sessionId: 'session',
    toolName: 'bash', reason: 'Approve', args: '{}', isDestructive: true,
  });
  const failure = { type: 'PERMISSION_RESPONSE_RESULT' as const, id: 'call', approvalId: 'token', success: false };
  assert.equal(chatReducer(requested, failure).messages[0].permissionRequest?.status, 'pending');
  const delivered = chatReducer(requested, { ...failure, success: true });
  assert.equal(chatReducer(delivered, failure).messages[0].permissionRequest?.status, 'allowed');
  for (const settled of [
    chatReducer(requested, { ...failure, expired: true }),
    chatReducer(requested, { type: 'TOOL_RESULT', id: 'call', name: 'bash', output: '', success: false, durationMs: 0 }),
    chatReducer(requested, { type: 'GENERATION_STOPPED' }),
  ]) {
    assert.equal(chatReducer(settled, failure).messages[0].permissionRequest?.status, 'expired');
  }
}
testUnanswerablePermissionStaysClosed();

function testReloadReusesIdForMultiSegmentReasoning() {
  const priorAssistant = {
    id: 'assistant-keep',
    role: 'assistant' as const,
    text: '最终回答',
    timestamp: 1,
    blocks: [
      { id: 'r1', type: 'reasoning' as const, content: '先查文件。' },
      { id: 't1', type: 'text' as const, content: '中间说明' },
      { id: 'r2', type: 'reasoning' as const, content: '再检查结果。' },
    ],
  };
  const state = chatReducer({
    ...initialState,
    messages: [
      { id: 'user-keep', role: 'user', text: '任务', timestamp: 1 },
      priorAssistant,
    ],
    historySessionId: 'session-a',
  }, {
    type: 'LOAD_SESSION_MESSAGES',
    sessionId: 'session-a',
    messages: [
      { role: 'user', content: '任务' },
      { role: 'assistant', content: '最终回答' },
    ],
    restoredReasoning: [{ index: 1, content: '先查文件。再检查结果。' }],
  });
  assert.equal(state.messages[1].id, 'assistant-keep');
  const reasoning = (state.messages[1].blocks ?? [])
    .filter((block) => block.type === 'reasoning')
    .map((block) => block.content);
  assert.deepEqual(reasoning, ['先查文件。再检查结果。']);
}
testReloadReusesIdForMultiSegmentReasoning();

function testPermissionResolvedElsewhereIsPutAway() {
  const requested = chatReducer(startAssistantState(), {
    type: 'PERMISSION_REQUEST', id: 'call', approvalId: 'token', sessionId: 'session',
    toolName: 'bash', reason: 'Approve', args: '{}', isDestructive: true,
  });
  const status = (state: typeof requested) => state.messages[0].permissionRequest?.status;
  assert.equal(status(chatReducer(requested, { type: 'PERMISSION_RESOLVED', id: 'call', approvalId: 'older' })), 'pending');
  const resolved = chatReducer(requested, { type: 'PERMISSION_RESOLVED', id: 'call', approvalId: 'token' });
  assert.equal(status(resolved), 'resolved');
  // Neither the tool's result nor a click that lost the race brings back a card or an "expired" note.
  assert.equal(status(chatReducer(resolved, { type: 'TOOL_RESULT', id: 'call', name: 'bash', output: '', success: true, durationMs: 0 })), 'resolved');
  assert.equal(status(chatReducer(resolved, { type: 'PERMISSION_RESPONSE_RESULT', id: 'call', approvalId: 'token', success: false, expired: true })), 'resolved');
}
testPermissionResolvedElsewhereIsPutAway();

function testLateStreamingReasoningIsPlacedBeforeRoundAnswer() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '最终回答' });
  // A late reasoning chunk (old daemon / retried stream) must not append
  // behind the answer in the live streaming message.
  state = chatReducer(state, { type: 'APPEND_REASONING', content: '迟到的思考' });
  state = chatReducer(state, { type: 'APPEND_REASONING', content: '继续' });

  const message = state.messages[0];
  assert.deepEqual(message.blocks?.map((block) => block.type), ['reasoning', 'text']);
  const reasoning = message.blocks?.[0];
  const answer = message.blocks?.[1];
  assert.equal(reasoning?.type === 'reasoning' ? reasoning.content : undefined, '迟到的思考继续');
  assert.equal(answer?.type === 'text' ? answer.content : undefined, '最终回答');
  assert.equal(reasoning?.round, 0);
  assert.equal(answer?.round, 0);

  // The same block order after generation settles must keep the answer visible.
  state = chatReducer(state, { type: 'GENERATION_DONE' });
  const grouped = groupTurnBlocks(state.messages);
  assert.deepEqual(grouped.answerTextParts, ['最终回答']);
  assert.deepEqual(grouped.processBlocks.map((item) => item.block.type), ['reasoning']);
}

function testReasoningAfterToolResultOpensNextRound() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '先看文件' });
  state = chatReducer(state, { type: 'TOOL_BATCH_START', calls: [{ id: 't1', name: 'read_file', args: '{}' }] });
  state = chatReducer(state, { type: 'TOOL_RESULT', id: 't1', name: 'read_file', output: 'ok', success: true, durationMs: 1 });
  state = chatReducer(state, { type: 'APPEND_REASONING', content: '再想一步' });
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '最终回答' });

  const message = state.messages[0];
  assert.deepEqual(message.blocks?.map((block) => block.type), ['text', 'tool', 'reasoning', 'text']);
  assert.deepEqual(message.blocks?.map((block) => block.round ?? null), [0, 0, 1, 1]);

  const grouped = groupTurnBlocks(state.messages);
  assert.deepEqual(grouped.answerTextParts, ['最终回答']);
  assert.deepEqual(
    grouped.processBlocks.map((item) => item.block.type),
    ['text', 'tool', 'reasoning'],
  );
}
testLateStreamingReasoningIsPlacedBeforeRoundAnswer();
testReasoningAfterToolResultOpensNextRound();

function testMidThinkTurnEndsWithoutReorderingReasoning() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_REASONING', content: '只想到一半' });
  state = chatReducer(state, { type: 'GENERATION_DONE' });
  const message = state.messages[0];
  assert.deepEqual(message.blocks?.map((block) => block.type), ['reasoning']);
  assert.equal(message.blocks?.[0].type === 'reasoning' ? message.blocks[0].content : undefined, '只想到一半');
}
testMidThinkTurnEndsWithoutReorderingReasoning();

function testConsecutiveLateReasoningKeepsArrivalOrder() {
  const blocks = normalizeReasoningOrder([
    { id: 'r0', round: 0, type: 'reasoning', content: 'before' },
    { id: 'answer', round: 0, type: 'text', content: 'answer' },
    { id: 'a', round: 0, type: 'reasoning', content: 'A' },
    { id: 'b', round: 0, type: 'reasoning', content: 'B' },
    { id: 'next', round: 1, type: 'reasoning', content: 'next' },
  ], 'm');
  assert.deepEqual(blocks.map(b => 'content' in b && b.content), ['beforeAB', 'answer', 'next']);
}
testConsecutiveLateReasoningKeepsArrivalOrder();

function testNativeReasoningWinsOverPartialStream() {
  const state = chatReducer(initialState, {
    type: 'LOAD_SESSION_MESSAGES',
    messages: [
      { role: 'user', content: 'task' },
      { role: 'assistant', content: 'answer', reasoning: 'early + late' },
    ],
    restoredReasoning: [{ index: 1, content: 'early' }],
  });
  assert.deepEqual(state.messages[1].blocks?.map(b => 'content' in b && b.content), ['early + late', 'answer']);
}
testNativeReasoningWinsOverPartialStream();

function testLiveVerifyRoundKeepsSummaryVisible() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '总结：已提交，commit abc123。' });
  state = chatReducer(state, { type: 'MARK_INTERNAL_ROUND', origin: 'verify_cadence' });
  state = chatReducer(state, { type: 'TOOL_BATCH_START', calls: [{ id: 'v1', name: 'bash', args: '{}' }] });
  state = chatReducer(state, { type: 'TOOL_RESULT', id: 'v1', name: 'bash', output: 'ok', success: true, durationMs: 1 });
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '验证通过，全部完成。' });
  state = chatReducer(state, { type: 'GENERATION_DONE' });

  const toolBlock = state.messages[0].blocks?.find((block) => block.type === 'tool');
  assert.equal(toolBlock?.internalOrigin, 'verify_cadence');
  // The internal round must not share the summary's round number.
  const summaryBlock = state.messages[0].blocks?.find((block) => block.type === 'text');
  assert.notEqual(toolBlock?.round, summaryBlock?.round);

  const grouped = groupTurnBlocks(state.messages);
  assert.deepEqual(grouped.answerTextParts, [
    '总结：已提交，commit abc123。',
    '验证通过，全部完成。',
  ]);
  assert.deepEqual(grouped.processBlocks.map((item) => item.block.type), ['tool']);
}
testLiveVerifyRoundKeepsSummaryVisible();

function testLiveFailedVerifyRoundFoldsSummary() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '总结：已提交。' });
  state = chatReducer(state, { type: 'MARK_INTERNAL_ROUND', origin: 'verify_cadence' });
  state = chatReducer(state, { type: 'TOOL_START', id: 'v1', name: 'bash', args: '{}' });
  state = chatReducer(state, { type: 'TOOL_RESULT', id: 'v1', name: 'bash', output: 'exit 1', success: false, durationMs: 1 });
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '更正，验证失败。' });
  state = chatReducer(state, { type: 'GENERATION_DONE' });

  const grouped = groupTurnBlocks(state.messages);
  assert.deepEqual(grouped.answerTextParts, ['更正，验证失败。']);
}
testLiveFailedVerifyRoundFoldsSummary();

function testLiveWithoutInternalMarkerFallsBackToLastRound() {
  // Older daemon: no internal_round marker, so the heuristic keeps only the
  // last text round. This documents the fallback, not the preferred path.
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '总结：已提交。' });
  state = chatReducer(state, { type: 'TOOL_START', id: 'v1', name: 'bash', args: '{}' });
  state = chatReducer(state, { type: 'TOOL_RESULT', id: 'v1', name: 'bash', output: 'ok', success: true, durationMs: 1 });
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '验证通过。' });
  state = chatReducer(state, { type: 'GENERATION_DONE' });

  const grouped = groupTurnBlocks(state.messages);
  assert.deepEqual(grouped.answerTextParts, ['验证通过。']);
}
testLiveWithoutInternalMarkerFallsBackToLastRound();

function testHistoryVerifyRoundBlocksCarryInternalOrigin() {
  const state = chatReducer(initialState, { type: 'LOAD_SESSION_MESSAGES', messages: [
    { role: 'user', content: '请检查' },
    { role: 'assistant', content: '总结：已提交。' },
    { role: 'assistant', content: '', reasoning: 'checking', internal_origin: 'verify_cadence',
      tool_calls: [{ id: 'v1', name: 'bash', arguments: '{}' }] },
    { role: 'tool', content: 'ok', tool_result: { call_id: 'v1', success: true, summary: 'ok', line_count: 1 } },
    { role: 'assistant', content: '验证通过。' },
  ] });
  const items = groupDisplayTurns(state.messages);
  assert.equal(items.length, 1);
  const item = items[0];
  assert.ok(item.kind === 'turn');
  const verification = item.turn.assistants[1];
  assert.equal(verification.verificationRound, true);
  assert.equal(verification.blocks?.every((block) => block.internalOrigin === 'verify_cadence'), true);
  assert.deepEqual(groupTurnBlocks(item.turn.assistants).answerTextParts, ['总结：已提交。', '验证通过。']);
}
testHistoryVerifyRoundBlocksCarryInternalOrigin();

function completedFirstTurnState() {
  let state = chatReducer({ ...initialState, messages: [], queuedMessages: [] }, {
    type: 'ADD_USER_MESSAGE', text: '第一轮问题',
  });
  state = chatReducer(state, { type: 'START_GENERATION' });
  state = chatReducer(state, { type: 'TOOL_BATCH_START', calls: [{ id: 't1', name: 'read_file', args: '{}' }] });
  state = chatReducer(state, { type: 'TOOL_RESULT', id: 't1', name: 'read_file', output: 'ok', success: true, durationMs: 1 });
  state = chatReducer(state, { type: 'APPEND_TEXT', content: '第一轮最终答案。' });
  state = chatReducer(state, { type: 'GENERATION_DONE' });
  return state;
}

function testStandaloneAssistantNoticeDoesNotFoldPreviousTurn() {
  let state = completedFirstTurnState();
  const firstTurnId = state.messages[0].turnId;
  assert.equal(state.messages[1].turnId, firstTurnId);

  state = chatReducer(state, { type: 'ADD_ASSISTANT_MESSAGE', text: 'Signed in as AE.' });
  const notice = state.messages[2];
  assert.notEqual(notice.turnId, firstTurnId, 'standalone notice must own its own turn');

  const turns = groupDisplayTurns(state.messages).filter((item) => item.kind === 'turn');
  assert.equal(turns.length, 2);
  const first = turns[0];
  const second = turns[1];
  assert.ok(first.kind === 'turn' && second.kind === 'turn');
  // The earlier turn keeps its own answer; the notice cannot displace it.
  assert.deepEqual(groupTurnBlocks(first.turn.assistants).answerTextParts, ['第一轮最终答案。']);
  assert.deepEqual(groupTurnBlocks(second.turn.assistants).answerTextParts, ['Signed in as AE.']);
}
testStandaloneAssistantNoticeDoesNotFoldPreviousTurn();

function testNextTurnAssistantNeverJoinsPreviousTurn() {
  let state = completedFirstTurnState();
  const firstTurnId = state.messages[0].turnId;
  // A new generation without a preceding user message (e.g. resume) must not
  // attach to the completed turn and fold its answer.
  state = chatReducer(state, { type: 'RESUME_STREAMING' });
  assert.notEqual(state.messages[2].turnId, firstTurnId);
  const turns = groupDisplayTurns(state.messages).filter((item) => item.kind === 'turn');
  assert.equal(turns.length, 2);

  let next = chatReducer(completedFirstTurnState(), { type: 'ADD_USER_MESSAGE', text: '第二轮问题' });
  const secondUser = next.messages[2];
  next = chatReducer(next, { type: 'START_GENERATION' });
  assert.equal(next.messages[3].turnId, secondUser.turnId);
  assert.notEqual(next.messages[3].turnId, firstTurnId);

  const grouped = groupDisplayTurns(next.messages).filter((item) => item.kind === 'turn');
  assert.equal(grouped.length, 2);
  const first = grouped[0];
  assert.ok(first.kind === 'turn');
  assert.deepEqual(groupTurnBlocks(first.turn.assistants).answerTextParts, ['第一轮最终答案。']);
}
testNextTurnAssistantNeverJoinsPreviousTurn();

function testQueuedMessageStartsItsOwnTurn() {
  let state = completedFirstTurnState();
  const firstTurnId = state.messages[0].turnId;
  state = chatReducer(state, { type: 'ADD_QUEUED_MESSAGE', id: 'q1', text: '排队问题' });
  state = chatReducer(state, { type: 'queuedMessageSent', id: 'q1', text: '排队问题' });
  state = chatReducer(state, { type: 'START_GENERATION' });
  const user = state.messages[2];
  const assistant = state.messages[3];
  assert.equal(user.turnId, 'q1');
  assert.equal(assistant.turnId, user.turnId);
  assert.notEqual(assistant.turnId, firstTurnId);
}
testQueuedMessageStartsItsOwnTurn();

function testHistoryLoadScopesTurnsByUserMessage() {
  const state = chatReducer(initialState, { type: 'LOAD_SESSION_MESSAGES', messages: [
    { role: 'user', content: '第一轮' },
    { role: 'assistant', content: '第一轮答案。' },
    { role: 'user', content: '第二轮' },
    { role: 'assistant', content: '第二轮答案。' },
  ] });
  const [u1, a1, u2, a2] = state.messages;
  assert.equal(a1.turnId, u1.turnId);
  assert.equal(a2.turnId, u2.turnId);
  assert.notEqual(u1.turnId, u2.turnId);

  const turns = groupDisplayTurns(state.messages);
  assert.equal(turns.length, 2);
  for (const item of turns) {
    assert.ok(item.kind === 'turn');
    assert.equal(item.turn.assistants.length, 1);
  }
  const first = turns[0];
  const second = turns[1];
  assert.ok(first.kind === 'turn' && second.kind === 'turn');
  assert.deepEqual(groupTurnBlocks(first.turn.assistants).answerTextParts, ['第一轮答案。']);
  assert.deepEqual(groupTurnBlocks(second.turn.assistants).answerTextParts, ['第二轮答案。']);
}
testHistoryLoadScopesTurnsByUserMessage();

function testNoticeDuringStreamingDoesNotOwnTheRestOfTheTurn() {
  for (const terminal of ['GENERATION_DONE', 'GENERATION_STOPPED', 'GENERATION_ERROR'] as const) {
    let state = startAssistantState();
    state = chatReducer(state, { type: 'APPEND_TEXT', content: 'summary' });
    state = chatReducer(state, { type: 'ADD_ASSISTANT_MESSAGE', text: 'notice' });
    state = chatReducer(state, { type: 'RESUME_STREAMING' });
    state = chatReducer(state, { type: 'TOOL_START', id: 'cmd', name: 'bash', args: '{}' });
    state = chatReducer(state, {
      type: 'PERMISSION_REQUEST', id: 'cmd', sessionId: 's', toolName: 'bash',
      reason: 'check', args: '{}', isDestructive: false, approvalId: 'approval',
    });
    assert.equal(state.messages[0].permissionRequest?.status, 'pending');
    state = chatReducer(state, { type: 'TOOL_RESULT', id: 'cmd', name: 'bash', output: 'ok', success: true, durationMs: 1 });
    state = chatReducer(state, { type: 'APPEND_TEXT', content: '-final' });
    state = chatReducer(state, terminal === 'GENERATION_ERROR'
      ? { type: terminal, message: 'failed' } : { type: terminal });
    const [reply, notice, error] = state.messages;
    assert.equal(reply.text, 'summary-final');
    assert.equal(reply.toolCalls?.[0].output, 'ok');
    assert.equal(reply.streaming, false);
    assert.equal(notice.text, 'notice');
    assert.equal(notice.blocks?.length, 1);
    assert.notEqual(reply.turnId, notice.turnId);
    if (terminal === 'GENERATION_ERROR') assert.equal(error.turnId, reply.turnId);
    const late = chatReducer(state, { type: 'APPEND_TEXT', content: 'late' });
    assert.deepEqual(late.messages, state.messages);
  }
}
testNoticeDuringStreamingDoesNotOwnTheRestOfTheTurn();

function testVerificationBatchWithReasoningAndStatus() {
  for (const success of [true, false]) {
    let state = startAssistantState();
    state = chatReducer(state, { type: 'APPEND_TEXT', content: 'summary' });
    state = chatReducer(state, { type: 'MARK_INTERNAL_ROUND', origin: 'verify_cadence' });
    state = chatReducer(state, { type: 'APPEND_REASONING', content: 'checking' });
    state = chatReducer(state, { type: 'APPEND_TEXT', content: 'running checks' });
    state = chatReducer(state, { type: 'TOOL_BATCH_START', calls: ['a', 'b'].map(id => ({ id, name: 'bash', args: '{}' })) });
    state = chatReducer(state, { type: 'TOOL_RESULT', id: 'b', name: 'bash', output: 'ok', success: true, durationMs: 1 });
    assert.equal(state.messages[0].openInternalOrigin?.round, 1);
    state = chatReducer(state, { type: 'STREAM_WARNING', message: 'slow' });
    state = chatReducer(state, { type: 'TOOL_RESULT', id: 'a', name: 'bash', output: success ? '' : 'failed', success, durationMs: 1 });
    assert.equal(state.messages[0].openInternalOrigin, undefined);
    state = chatReducer(state, { type: 'APPEND_REASONING', content: 'conclusion' });
    state = chatReducer(state, { type: 'APPEND_TEXT', content: 'result' });
    state = chatReducer(state, { type: 'GENERATION_DONE' });
    const blocks = state.messages[0].blocks!;
    assert.deepEqual(blocks.filter(b => b.internalOrigin === 'verify_cadence').map(b => b.type),
      ['reasoning', 'text', 'tool', 'tool', 'status']);
    assert.deepEqual(groupTurnBlocks(state.messages).answerTextParts, success ? ['summary', 'result'] : ['result']);
  }
}
testVerificationBatchWithReasoningAndStatus();

function testRejectedCheckWithoutToolStartKeepsCorrection() {
  let state = startAssistantState();
  state = chatReducer(state, { type: 'APPEND_TEXT', content: 'summary' });
  state = chatReducer(state, { type: 'MARK_INTERNAL_ROUND', origin: 'verify_cadence' });
  state = chatReducer(state, {
    type: 'PERMISSION_REQUEST', id: 'cmd', sessionId: 's', toolName: 'bash',
    reason: 'check', args: '{}', isDestructive: false, approvalId: 'approval',
  });
  state = chatReducer(state, { type: 'TOOL_RESULT', id: 'cmd', name: 'tool', output: 'denied', success: false, durationMs: 0 });
  state = chatReducer(state, { type: 'APPEND_TEXT', content: 'not verified' });
  state = chatReducer(state, { type: 'GENERATION_DONE' });
  assert.equal(state.messages[0].permissionRequest?.status, 'expired');
  assert.deepEqual(groupTurnBlocks(state.messages).answerTextParts, ['not verified']);
}
testRejectedCheckWithoutToolStartKeepsCorrection();

function testRepeatedTurnIdKeepsTheNextReplyWithTheNewUserMessage() {
  const messages = ['user', 'assistant', 'user', 'assistant'].map((role, index) => ({
    role: role as 'user' | 'assistant', id: String(index), turnId: 'repeat', text: String(index), timestamp: index,
  }));
  const items = groupDisplayTurns(messages);
  assert.deepEqual(items, groupDisplayTurns(messages));
  assert.deepEqual(items.map(item => item.kind === 'turn' && item.turn.assistants.map(msg => msg.id)), [['1'], ['3']]);
}
testRepeatedTurnIdKeepsTheNextReplyWithTheNewUserMessage();
