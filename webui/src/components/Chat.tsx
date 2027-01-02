import { BEFORE_REPAIR, saveRelayDraft, takeRelayDraft } from '../lib/relayDraft';
import { ask } from '../lib/ask';
import { hasRelayPairing, relayRouteTag, ApiTransportError, ApiStreamInterruptedError } from '../lib/transport';
import {connectConversationStop, conversationStopOwner, watchConversationStop} from '../lib/dshShortcuts';
import { type CommandOverlay, ComposerOverlays, LiveTurnTail, SessionTurnTail, SessionToolCard, SessionInputDock, useDshBrowserCatalog, useIsToolCard, notifyChatRuntimeChanged } from './DshCardCatalog';
import { draftAttachments, editComposerDraft, emptyComposerDraft, sessionAttachmentIds, type DraftAttachment, type ComposerDraft } from '../lib/composerDraft';
import { PromptHistory, promptHistoryDirection } from '../lib/promptHistory';
import { useComposerToolbarHold } from '../lib/composerFocus';
import { ConnectionStatus } from './ConnectionStatus';
import { HistoryLoading } from './HistoryLoading';
import { TurnArtifactsCard } from './TurnArtifactsCard';
import { MessageImages, PendingImages } from './MessageImages';
import { displayHistoryUser, displayImageMarkers } from '../lib/historyMessages';
import { preservedHistoryPrefix } from '../lib/historyPaging';
import { GoalRecoveryStatus } from './GoalRecoveryStatus';
import { LiveGoalBar } from './LiveGoalBar';
import { GitBranch } from './GitBranch';
import { HooksDialog } from './HooksDialog';
import { TaskSpecifications } from './TaskSpecifications';
import { ApiCallError, RelayRejectedError, sessionNotConnected, getTurnRecap, importPatchFile, postLiveGoalAction, postLiveGoalStart, taskSpecs, transcribeRecording, voiceCapabilities, type MenuPrompt, answerMenuPrompt, openPluginCommandMenu, closePluginCommandMenu, listPluginCommands, callDshBrowserCommand, runPluginCommand, type PluginCommand } from '../api';
import { createPortal } from 'preact/compat';
import { Fragment, type ComponentChildren } from 'preact';
import { hasProcessRow, lastWords, processSummary, processView, turnProcesses, type ProcessChoice, type ProcessView, type TurnProcess } from '../lib/turnProcess';
import { joinedMessages } from '../lib/turnBoundary';
import { SessionBrowse } from './SessionBrowse';
import { FestiveBanner } from './FestiveBanner';
import { LandingRuntimes } from './LandingRuntimes';
import { BrowseActivityStatus } from './BrowseActivityStatus';
import { browseActiveTurn } from '../lib/browseTurn';
import { appendReplyText, ReplyStream, replyNotice, withoutPendingInputs, withoutSend } from '../lib/replyStream';
import { BrandMark } from './BrandMark';
import { TodoGuidanceSources } from './TodoGuidanceSources';
import type { ConversationInfo } from './SessionInfo';
import { nextContextSummary } from '../lib/contextSummaries';
import { commandCompactNotices, liveCompactNotices } from '../lib/compactNotices';
import { groupedTimelinePage } from '../lib/groupedTimeline.ts';
import { adjacentTimelineStart, archivedMessage, assistantTurnRange, boundedTimelineRange, cacheSession, residentStart, rowsInView, segmentMessages, speaks, targetTimelineStart, timelineLimits } from '../lib/timelineMemory';
import { useTimelineMessages, useTimelinePage, useTimelineSearch } from '../lib/useTimelineMessages';
import { loadAfterSessionSwitch, readHistoryPage, type InitialHistoryState } from '../lib/sessionSwitch';
import { detectSlashMenuQuery, type SlashMenuItem } from '../lib/slashCommands';
import { RECAP_PROMPTS, RecapWait } from '../lib/turnRecap';
import { useSkills, refreshSkills, invalidateSkills } from '../skills';
import type { LiveGoalProgress, LiveLoopProgress, SessionActivity, VoiceCapabilities } from '../api';
// Task 13 — Chat view with streaming rendering
// Task 15 — sessionId + cwd lifted to App
//
// 本文件承载对话主视图：消息时间线渲染、流式输出、工具调用展示、
// 输入与发送、技能/@提及、同步模式、权限卡、会话内消息搜索浮动框
// (Cmd/Ctrl+F 呼出,Esc 关闭,searchOpen/search/visibleMessages/navMatch/.msg-search-float)、
// 消息发送时间标记 (formatMsgTime/formatMsgTimeFull + .msg-time) 的实现亦在此文件。
//
// ─── bot review 已闭环项 (会话内搜索, PR #602) ───
//   stale closure → ad2f8da6 + cc5afff5 (matchIdxRef + navMatch);
//   backdrop-filter 前缀 → ad2f8da6; focus-visible 焦点环 → ad2f8da6;
//   零匹配时隐藏按钮 → ad2f8da6; key={origIdx} → d4f4d3d4;
//   死代码 backdrop-filter → d4f4d3d4; 导航抽公共函数 → d4f4d3d4;
//   会话切换重置搜索 → 4dc06a01; Firefox 清除按钮 → 4dc06a01 (type="text");
//   visibleMessages useMemo + border-radius 死代码.
//
// ─── bot review response ledger (feat/webui-msg-send-time, PR #601) ───
// 每条 bot 审查意见均在代码层响应,对应 commit 与修法如下:
//   • P2  pointer-events:none 阻断 title tooltip  → ac7d3810  删除该属性,仅留 user-select:none,见 app.css .msg-time 注释
//   • P3  formatMsgTime 硬编码 "昨天"              → ac7d3810  改为接受 Translate 函数,走 i18n key time.yesterday/sameYear/otherYear
//   • Low pad 在 formatMsgTime/formatMsgTimeFull 重复 → 603d68f1 提取为模块顶层 pad2
//   • Low sameDay 在 formatMsgTime 体内重建闭包     → 603d68f1 提取为模块顶层函数
//   • P2  SessionDetail.created_at (epoch seconds) 与 MessageInfo.created_at (epoch ms) 单位不一致
//        → 23fb3db4 标注单位差异;统一为毫秒,见 lib.rs get_session_detail
//   • P3  !ts 守卫把 ts=0 误判无效                  → 23fb3db4  formatMsgTime 改为 ts == null || !Number.isFinite(ts)
// 我们愿意根据再审意见继续优化。

import { rankSessionReferences, sessionReferenceToken } from '../lib/sessionReferences';
import { sessionReferenceCandidates, setDefaultModel } from '../api';
import { VNode } from 'preact';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'preact/hooks';
import { SseEventTooLargeError, streamChat, stopChat, cancelDetachedChat, getActiveChatSessions, SSEEvent, getSessionPage, type DisplayHistoryCursor, SessionMetaWithProject, getModels, type ModelInfo, ImageData, streamLive, getStoppableTurn, postLiveMessage, postLiveQueue, postLiveQueueAction, type LiveQueuedItem, postLiveStop, postLivePermission, postLiveProvider, RunningModeUnchanged, postModeSelection, getModeModels, getApprovalMode, ApprovalMode, postLiveSwitchSession, LiveWireEvent, SessionMessage, listDir, searchFiles, changeDir, postConfigReload, postCommand, getLivePersona, followUp, postLiveCompact, postUserInputAnswer, postLivePolicyInterventionResolution, type CommandResult, type RoutedUserInputRequest, type PolicyInterventionEvent, type TurnStats } from '../api';
import {
  parseSlashCommand,
  buildCommandMap,
  dispatchSlashCommand,
  buildSlashMenuItems,
  FRONTEND_COMMANDS,
  type SlashHandlers,
} from '../lib/slashCommands';
import { resolvePendingAfterDecision } from '../lib/pendingPermission';
import { handBackDraft, OwnQueued, tabStorage } from '../lib/liveQueueHandBack';
import { fileToImageData, MAX_RAW_BYTES } from '../lib/imageAttach';
import { isDuplicateTrailingNotice } from '../lib/notices';
import { ModeRequests, beginModeSwitch, completeModeSwitch, failModeSwitch, initModeState, modeForQueuedPrompt } from '../lib/modeSwitch';
import { Markdown } from './Markdown';
import { isRetainedHistoryUserMessage } from '../lib/historyMessages';
import { CompactionHistory } from './CompactionHistory';
import { historyMessages } from '../lib/inlineHistory';
import { TurnNavRail } from './TurnNavRail';
import { getSessionTranscript, type TranscriptTurn } from '../api';
import { goalRoundKey, goalRoundOpening } from '../lib/goalRound';
import { connectEscapeStop } from '../lib/escapeStop';
import { deriveTurnNavigation, createTurnNavigationIntent, turnAtReadingSpan } from '../lib/turnNavigation';
import { ModelSelector } from './ModelSelector';
import { mayFollowModelDefault, type RuntimeModelIdentity } from '../lib/modelIdentity';
import { namedModel } from '../lib/modelMenu';
import { ModeSelector } from './ModeSelector';
import { AttachMenu } from './AttachMenu';
import { FilePicker } from './FilePicker';
import { PermissionCard } from './PermissionCard';
import { UserInputCard } from './UserInputCard';
import { PolicyInterventionCard } from './PolicyInterventionCard';
import {
  discardVoiceRecording,
  hasAndroidHost,
  openWithHost,
  startVoiceInput,
  startVoiceRecording,
  stopVoiceRecording,
  takeShares,
  takeVoiceText,
} from '../lib/androidHost';
import { VoiceFallbackDialog } from './VoiceFallbackDialog';
import { useProcessDetail, useSettings, useT } from '../settings';
import type { MsgKey } from '../i18n';
import {
  applyAtMentionSelection,
  detectAtMentionRange,
  ensureActiveDescendantVisible,
  splitAtToken,
} from '../lib/atMention';
import { appendToolOutput, completedToolPatch, historyToolPatch, historyToolRow, settlePendingToolParts, toolIntent, updateToolProgress, upsertToolPart, type ToolRow, type MsgPart } from '../lib/toolRows';
import { groupToolRuns, NO_RUNS, shouldShowToolRow, type ToolRuns } from '../lib/toolRuns';
import { ToolRun } from './ToolRun';
import { ToolTypeIcon } from './ToolIcon';
import { backgroundPresentation, groupEmptyPolls, type PollGroups } from '../lib/backgroundTools';
import { commitTodoCall, todoToolDetail, type TodoTitles } from '../lib/todoToolDetail';
import {
  applyTodoCall,
  isTodoTool,
  projectTodoCalls,
  reduceTodoPanelVisibility,
  restoreTodoProjection,
  type TodoItem,
  type TodoProjectionCall,
} from '../lib/todoState';
import {
  assistantTurnEndFlags,
  isInternalHistoryAssistantMessage,
  isInternalHistoryUserMessage,
  isUserInterruptionMessage,
  shouldShowAssistantTimestamp,
} from '../lib/historyMessages';
import {
  activeTurnSubmissionDisposition,
  chatRecoveryPolicy,
  classifyChatDone,
  createLiveLifecycleState,
  incompleteReason,
  isCurrentChatStream,
  liveDetachDisposition,
  liveSessionSwitchDisposition,
  liveSnapshotQueueDisposition,
  reduceChatRecovery,
  reduceLiveLifecycle,
  resolveUserInputRequest,
  completeUserInputRequest,
  retainContinuedUserInput,
  restoreLiveSnapshot,
  sessionHeldElsewhere,
  syncAttachDisposition,
  type ChatRecoveryEvent,
  type ChatRecoveryState,
} from '../lib/chatTerminal';
import { terminalFollow } from '../lib/terminalFollow';
import { leavesRunning } from '../lib/sessionBrowse';
import {
  acknowledgeLiveSteers,
  isSteerPending,
  pendingSteersToDraft,
  reconcileSteerReceipt,
  shouldApplySteerProviderFallback,
  type PendingLiveSteer,
} from '../lib/liveSteer';
import { createScrollRestoration } from '../lib/scrollRestoration';
import { hasCoarsePointer, shouldSendComposerOnEnter } from '../lib/composerKeyboard';
import { randomId } from '../lib/randomId';
import { historyAboveTurn } from '../lib/historyMerge';
import { QueuedCards } from './QueuedCards';
import { Notice } from './Notice';
import { SkeletonConversation, WorkingMark } from './Loading';
import { ArrowDown, ArrowUp, ChatIcon, ChevronDown, CloseIcon, CompressIcon, CopyIcon, DiffIcon, FileIcon, FolderIcon, InfoIcon, ListIcon, ReviewIcon, ShieldIcon, SparklesIcon, SuccessIcon, SyncIcon, TargetIcon, TerminalIcon, UndoIcon, WarningIcon, PuzzleIcon } from './icons';
import { copyToClipboard } from '../lib/clipboard';
import { showToast } from '../lib/toast';
import { completedTurnStats, formatTurnDuration, formatTurnTime, formatTurnTokens, turnCacheHit, turnTokensReported } from '../lib/turnStats';
import { disposeNotifications, maybeNotifyTurnFinished } from '../lib/notifications';
import { filesByAssistantIndex, recordedArtifacts, type TurnFiles, artifactsByAssistantIndex, resolveArtifactPath, type TurnArtifact } from '../lib/turnArtifacts';

import { visibleWebSources, webSourceUpdate, webSourceUpdates, webSourcesByTurnEnd, type WebSource, type WebSourceUpdate } from '../lib/webSources';

interface Message {
  /** The browser-local assistant placeholder, stable through timeline splits. */
  replyId?: string;
  /** The reply to no message: the turn started by itself (see `selfStartedTurns`). */
  selfStarted?: boolean;
  /** How long such a turn ran; others count from their message. */
  turnDuration?: number;
  retryDiagnostics?: string[];
  turnStop?: string;
  recapKey?: string;
  recap?: string;
  sourceSeq?: number;
  specPinned?: boolean;
  contextSummary?: boolean;
  archiveKey?: string;
  archiveBytes?: number;
  archiveArtifacts?: TurnArtifact[];
  archiveWebSources?: WebSourceUpdate[];
  processSummary?: ReturnType<typeof processSummary>;
  retainedHistory?: boolean;
  role: 'user' | 'assistant' | 'system';
  parts: MsgPart[];
  images?: ImageData[];
  /** Epoch ms this message was sent/received (PR #562 send-time labels).
   *  Live user messages use submission time and assistant messages receive a
   *  timestamp only at the terminal boundary. Persisted history carries the
   *  corresponding start/completion timestamp from the transcript. Optional so the
   *  type stays backward-compatible with the few code paths that build a
   *  Message literal without a clock (e.g. the queued-placeholder). */
  ts?: number;
  /** The server turn opened by this user input, when acknowledged. */
  turnId?: number;
  /** Sent into the turn under way, as it was seen live (see `joinedMessages`). */
  joinsTurn?: boolean;
  /** Browser-local correlation for an optimistic /live submission. Never persisted. */
  pendingSteerId?: string;
  /** Correlates the optimistic messages for a /chat request through timeline archiving. */
  chatRequestId?: string;
  /** Local viewport anchor; never part of session persistence. */
  turnAnchorId?: string;
}

interface QueuedMessage {
  id: number;
  owner: string | null;
  text: string;
  images?: ImageData[];
  approvalMode?: ApprovalMode;
}

/** Concatenate only the authored text, excluding tools and diagnostics. */
function messageText(m: Message): string {
  return m.parts.reduce((acc, p) => (p.kind === 'text' ? acc + p.text : acc), '');
}

/** Stable across tabs because every observer receives the same terminal stats. */
function notificationDedupeKey(
  sessionId: string | undefined,
  stopReason: string | undefined,
  stats: TurnStats | undefined,
): string | undefined {
  if (!sessionId || !stats) return undefined;
  return [
    sessionId,
    stopReason ?? 'finished',
    stats.duration_ms,
    stats.rounds,
    stats.tool_calls,
    stats.prompt_tokens,
    stats.completion_tokens,
  ].join(':');
}

/** Zero-pad a local date/time component to 2 digits. */
const pad2 = (n: number) => (n < 10 ? '0' + n : '' + n);

/** Local wall clock: compact user metadata, full dates for tooltips and replies. */
function formatMsgTime(ts: number | undefined, compact = false): string {
  // P3 修复: 用 ts == null 而非 !ts,避免把 ts=0 (epoch 1970) 误判为无效。
  // 实际消息时间戳不会是 0,但严格区分 "缺失" 与 "值为 0" 更正确。
  if (ts == null || !Number.isFinite(ts)) return '';
  const d = new Date(ts);
  if (isNaN(d.getTime())) return '';
  if (compact) return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

/** Format all parts of a message as readable text (including tool calls and their
 *  output), matching what is displayed on the page. Used by the copy button to
 *  copy the full visible content of an assistant turn. */
function messageFullText(m: Message, t: ReturnType<typeof useT>): string {
  const lines: string[] = [];
  for (const p of m.parts) {
    if (p.kind === 'text') {
      lines.push(p.text);
    } else if (p.kind === 'tool') {
      const tool = p.tool;
      lines.push(`🔧 ${displayToolName(tool.name)}`);
      const detail = formatToolDetail(tool.name, tool.args);
      if (detail) lines.push(`   ${detail}`);
      if (tool.args) lines.push(`   ${t('tool.args')}: ${tool.args}`);
      if (tool.output) lines.push(`   ${t(tool.outputIsSummary ? 'tool.outputSummary' : 'tool.output')}: ${tool.output}`);
    } else if (p.kind === 'notice') {
      lines.push(p.text);
    } else if (p.kind === 'rate_limited') {
      lines.push(p.text);
    }
  }
  return lines.join('\n');
}

/** Whether a message contains any tool segments. */
function messageHasTools(m: Message): boolean {
  return m.parts.some((p) => p.kind === 'tool');
}

/** An error's own sentence; without the `Error:` that `String` puts before it. */
function failureMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

// A disconnected relay does not change which runtime owns the conversation.
function relayUnavailable(error: unknown): boolean {
  return hasRelayPairing() && (error === undefined || error instanceof ApiTransportError || error instanceof ApiStreamInterruptedError
    || (error instanceof ApiCallError
      ? [401, 403, 404, 408, 429].includes(error.status) || error.status >= 500
      : error instanceof TypeError || (error instanceof Error && error.name === 'AbortError')));
}

/** Max attached images per message. */
const MAX_IMAGES = 6;
const IMAGE_REJECTED = 'Image input rejected: ';
/** Raw-size cap before we even try to decode; anything below is downscaled, not
 *  rejected (a phone photo is 3–8 MB and must still be attachable). */
const MAX_RAW_MB = Math.round(MAX_RAW_BYTES / (1024 * 1024));

/**
 * 去掉 daemon 为「非视觉主模型」注入的图片识别（VL）标注块——它只是给盲文本模型读图的
 * 内部上下文，不该显示在用户的输入气泡里（用户看到的应只是自己打的字 + 图片缩略图）。
 * 标注块由 daemon 追加在原文之后，与 `live_api.rs::preprocess_live_caption` /
 * `lib.rs::process_chat_request` 的格式耦合：`\n\n[图片内容（由 X 识别）]\n…` 或
 * `\n\n[图片识别失败]`（原文为空时无前导换行）。仅影响显示；存储/喂给模型的文本不变。
 */
function stripVisionAnnotation(text: string): string {
  return displayHistoryUser(text).text;
}

interface TokenUsage {
  prompt: number;
  completion: number;
  total: number;
}

interface PermissionRequestEvent {
  type: 'permission_request';
  session_id: string;
  tool_name: string;
  reason: string;
  call_id: string;
  approval_id?: string;
  arguments: unknown;
  allow_all_bash?: boolean;
  can_edit_command?: boolean;
  once?: boolean;
  project_rule?: { rule: string; file: string };
}

interface ChatProps {
  browseSession?: SessionMetaWithProject | null;
  onReturnToBound?: () => void;
  onContinueBrowse?: () => void;
  /** The browsed history is on screen at its end (nobody is reading back). */
  onBrowseReadingEnd?: (atEnd: boolean) => void;
  /** Whether this page shares the live runtime, and whether that runtime still
   *  owes the bound session work between turns (a goal, a loop, a queue).
   *  `mayLeaveRunning`: its running turn goes on without this page.
   *  `terminalAsks`: it is on the terminal's screen with a question. */
  onRuntimeState?: (state: { shared: boolean; pendingWork: boolean; compacting: boolean; mayLeaveRunning: boolean; terminalAsks: boolean }) => void;
  /** Set while a runtime this page cannot switch to (a TUI in another terminal) holds the browsed session. */
  browseActivity?: SessionActivity | null;
  onForkBrowse?: () => void;
  browseForking?: boolean;
  browseForkError?: string | null;
  onExecutionState?: (active: boolean) => void;
  sessionId: string | null;
  onSessionId: (id: string) => void;
  onForkSession?: () => Promise<void>;
  cwd: string;
  onPermission: (req: PermissionRequestEvent) => void;
  /** App-owned `/chat` approval projected into this component's composer seat. */
  pendingPermission?: PermissionRequestEvent | null;
  /** 审批已被解决时通知 App 清掉 /chat 的审批卡片：传 call_id 仅在匹配时清（工具已执行），
   *  传 null 则无条件清（回合 done/stopped/error 或用户中止——此时不可能再有待批准项）。 */
  onPermissionResolved?: (callId: string | null, approvalId?: string) => void;
  /** Metadata of the currently-active session (for loading history) */
  activeSession?: SessionMetaWithProject | null;
  /** 刷新后正按 URL 短 id 还原会话；为 true 时抑制新建落地页，避免闪屏。 */
  restoring?: boolean;
  /** /live turn 完成后通知 App 刷新侧栏列表（session 已落盘，列表需更新）。 */
  onLiveTurnDone?: () => void;
  /** 首条消息发出瞬间上报标题（取消息前 10 字），供 App 乐观插入侧栏，
   *  让会话即时出现；待后端落盘并自动命名后，列表刷新会换成真实标题。 */
  onOptimisticSession?: (title: string) => void;
  /** 打开工作目录选择器（cwd 面包屑已从顶栏移到输入框下方，由本组件渲染）。 */
  onOpenCwd?: () => void;
  /** 另一端（TUI /cd、worktree、其他 webui tab）切了工作目录：实时流送来 working_dir
   *  事件时上报新路径，供 App 更新 cwd 面包屑 + 侧栏目录过滤。 */
  onCwdChanged?: (dir: string) => void;
  /** 会话有了新名字（模型起的，或在终端、别的页面改的）：实时流送来
   *  session_renamed 事件时上报，供 App 更新标题头和侧栏那一行，无需重拉列表。 */
  onSessionRenamed?: (id: string, name: string) => void;
  /** 上报是否处于落地（空对话）态，供 App 决定是否显示会话标题头。 */
  onLanding?: (landing: boolean) => void;
  /** What the session panel shows but only the conversation knows. */
  onConversationInfo?: (info: ConversationInfo) => void;
  /** 侧栏「技能」菜单选中的技能：变化时把 `/name ` 插入输入框。 */
  skillInsert?: { name: string; seq: number } | null;
  onOpenPage: (page: 'skills' | 'mcp') => void;
  /** The model settings, on the form that adds a provider when `add`. */
  onOpenModelSettings?: (add: boolean) => void;
  onSignIn?: () => void;
  /** A scoped new-task request. Prefill only; never submits or writes a task. */
  composerInsert?: { text: string; seq: number; sessionId: string } | null;
  /** Go on with the turn this session was cut off in, once it is open. */
  continueSession?: string | null;
  onContinued?: () => void;
  /** 打开插件页：落地区「还差 N 个基础运行时」的唯一入口。 */
  onOpenPackages?: () => void;
}

function formatArgs(args: unknown): string {
  if (typeof args === 'string') return args;
  try {
    return JSON.stringify(args);
  } catch {
    return String(args);
  }
}

// The VISIBLE truncation is done by CSS ellipsis at the real row width
// (.tool-name-secondary flexes to fill the row), so the preview length
// follows the screen/window width. This cap is only a DOM-size guard for
// pathological args (e.g. a tool fed a whole file); 1000 is far beyond any
// realistic single-row character count, so it never truncates before the
// screen edge — full args remain available by expanding the row.
function abbreviateArgs(args: string, maxLen = 1000): string {
  if (args.length <= maxLen) return args;
  return args.slice(0, maxLen) + '…';
}

// Mirror of the TUI's `display_tool_name` (event_loop/mod.rs): MCP wire names
// `mcp__server__tool` render as `mcp · server · tool`; everything else is
// snake_case → PascalCase (`read_file` → `ReadFile`). Keeps the webui's tool
// headers identical to the terminal instead of showing raw `mcp__…` names.
function displayToolName(name: string): string {
  if (name.startsWith('mcp__')) {
    const rest = name.slice('mcp__'.length);
    const i = rest.indexOf('__');
    if (i >= 0) return `mcp · ${rest.slice(0, i)} · ${rest.slice(i + 2)}`;
  }
  return name
    .split('_')
    .filter((w) => w.length > 0)
    .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
    .join('');
}

// Mirror of the TUI's `format_tool_detail`: a compact human-readable summary
// of a call's arguments (e.g. MCP calls as `key: "value", …` instead of raw
// JSON). `argsJson` is the stored arguments string; the full raw args stay
// available by expanding the row. Returns '' when there's nothing useful to
// show (the header then shows just the name, like the TUI).
function formatToolDetail(name: string, argsJson: string, todoTitles: TodoTitles = new Map()): string {
  const todoDetail = todoToolDetail(name, argsJson, todoTitles);
  if (todoDetail !== null) return todoDetail;
  let v: Record<string, unknown>;
  try {
    const parsed = JSON.parse(argsJson);
    if (parsed === null || typeof parsed !== 'object') return '';
    v = parsed as Record<string, unknown>;
  } catch {
    return argsJson; // not JSON — show as-is rather than nothing
  }
  const getStr = (k: string): string => (typeof v[k] === 'string' ? (v[k] as string) : '');
  const basename = (p: string) => p.split('/').pop() || p;

  switch (name) {
    case 'read_file':
    case 'edit_file':
    case 'write_file':
    case 'create_file':
    case 'list_symbols':
      return getStr('file_path') ? basename(getStr('file_path')) : '';
    case 'read_symbol': {
      const sym = getStr('symbol');
      const file = getStr('file_path') ? basename(getStr('file_path')) : '';
      if (!sym) return file;
      if (!file) return sym;
      return `${sym} in ${file}`;
    }
    case 'glob':
    case 'grep':
      return getStr('pattern');
    case 'bash':
      return getStr('command');
    case 'list_directory':
    case 'change_dir':
      return getStr('path') || '.';
    case 'web_fetch':
      return getStr('url');
    case 'web_search':
      return getStr('query');
    case 'find_references':
    case 'trace_callees':
    case 'trace_callers':
    case 'trace_chain':
      return getStr('symbol');
    case 'blast_radius':
    case 'file_dependencies':
      return getStr('file') ? basename(getStr('file')) : '';
    case 'search_replace': {
      const s = getStr('search');
      const r = getStr('replace');
      if (s && r) {
        const parts = [`${s} → ${r}`];
        const glob = getStr('glob');
        const path = getStr('path');
        if (glob) parts.push(`glob: ${glob}`);
        if (path && path !== '.') parts.push(`path: ${basename(path)}`);
        return parts.join(', ');
      }
      return r || s || '';
    }
    case 'parallel_edit_files': {
      const files = Array.isArray(v.files) ? (v.files as unknown[]) : null;
      if (!files) return '';
      return files
        .map((e) => {
          const p = (e as Record<string, unknown>)?.path;
          return typeof p === 'string' ? basename(p) : null;
        })
        .filter((x): x is string => x !== null)
        .join(', ');
    }
    case 'use_skill':
      return getStr('name');
    default: {
      // MCP tools (`mcp__server__tool`): render args as `key: "value"` pairs.
      if (name.startsWith('mcp__')) {
        const pairs: string[] = [];
        for (const [k, val] of Object.entries(v)) {
          let s: string;
          if (typeof val === 'string') s = val;
          else if (typeof val === 'number' || typeof val === 'boolean') s = String(val);
          else if (val && typeof val === 'object') s = JSON.stringify(val);
          else continue;
          if (!s) continue;
          pairs.push(`${k}: "${s.replace(/"/g, '\\"')}"`);
        }
        if (pairs.length) return pairs.join(', ');
      }
      // Fallback: first present common single-key arg.
      for (const key of ['file_path', 'path', 'file', 'pattern', 'query', 'url', 'name', 'symbol', 'command']) {
        const s = getStr(key);
        if (s) return s;
      }
      return '';
    }
  }
}

// 识别「技能/文档型」用户消息：首个非空字符是 markdown 标题、且内容较长。
// TUI 调用 /skill 时会把整段 SKILL.md 模板塞进用户消息，webui 历史里会把它
// 渲染成一大坨原文；命中则返回标题文本用作折叠徽章标签，否则返回 null（普通气泡）。
const SKILL_COLLAPSE_MIN = 400;
function detectSkillContent(text: string): string | null {
  const trimmed = text.replace(/^\s+/, '');
  if (!trimmed.startsWith('#') || text.length < SKILL_COLLAPSE_MIN) return null;
  const firstLine = trimmed.split('\n', 1)[0];
  const title = firstLine.replace(/^#{1,6}\s*/, '').trim();
  return title || null;
}

// An open request allocates a menu on the daemon. Even when its view closes,
// receive its ID and release it before opening another menu for that session.
const menuChanges = new Map<string, Promise<void>>();
function queueMenuChange(session:string, change:(signal:AbortSignal) => Promise<void>) {
  const pending = (menuChanges.get(session) ?? Promise.resolve()).then(async () => {
    const request = new AbortController();
    // The daemon expires unused menus after 90 seconds. A stalled transport
    // must also release the browser's per-session queue.
    const deadline = setTimeout(() => request.abort(),90_000);
    try { await change(request.signal); } finally { clearTimeout(deadline); }
  });
  const settled = pending.catch(() => {});
  menuChanges.set(session,settled);
  void settled.then(() => {
    if (menuChanges.get(session) === settled) menuChanges.delete(session);
  });
  return pending;
}

const SLASH_ICONS: Record<string, typeof ReviewIcon> = {
  review: ReviewIcon, compact: CompressIcon, plan: ListIcon, build: ShieldIcon, goal: TargetIcon, diff: DiffIcon,
  undo: UndoIcon, fork: CopyIcon, context: InfoIcon, memory: ChatIcon, skills: SparklesIcon, mcp: PuzzleIcon,
};

export function Chat({ browseSession, onReturnToBound, onContinueBrowse, onBrowseReadingEnd, onRuntimeState, browseActivity, onForkBrowse, browseForking, browseForkError, onExecutionState, sessionId, onSessionId, onForkSession, cwd, onPermission, pendingPermission, onPermissionResolved, activeSession, restoring, onLiveTurnDone, onOptimisticSession, onOpenCwd, onCwdChanged, onLanding, onConversationInfo, skillInsert, onOpenPage, onOpenModelSettings, onSignIn, composerInsert, continueSession, onContinued, onSessionRenamed, onOpenPackages }: ChatProps) {
  const t = useT();
  const [compactTimeline, setCompactTimeline] = useState(() => window.matchMedia('(max-width: 767px)').matches);
  const limits = timelineLimits(compactTimeline);
  const { messages, setMessages, read: readTimelineMessage, hold: holdTimelineMessages } = useTimelineMessages<Message>(limits.resident, (message, key) => ({
    ...archivedMessage(message, key), processSummary: processSummary(message), archiveArtifacts: artifactsByAssistantIndex([message]).get(0),
    archiveWebSources: webSourceUpdates(message.parts),
  }), limits.residentBytes);
  type ServerHistory = { session: string; cursor?: DisplayHistoryCursor; baseline?: DisplayHistoryCursor };
  const [serverHistory, setServerHistoryState] = useState<ServerHistory>({ session: '' });
  const serverHistoryRef = useRef<ServerHistory>(serverHistory);
  function setServerHistory(value: ServerHistory) {
    serverHistoryRef.current = value;
    setServerHistoryState(value);
    setServerHistoryError(null);
  }
  const [serverHistoryLoading, setServerHistoryLoading] = useState(false);
  const [serverHistoryError, setServerHistoryError] = useState<{ session: string; expired: boolean } | null>(null);
  const serverHistoryRequest = useRef<AbortController | null>(null);
  const [timelineStart, setTimelineStart] = useState<number | null>(null);
  useEffect(() => {
    const media = window.matchMedia('(max-width: 767px)');
    const update = () => setCompactTimeline(media.matches);
    media.addEventListener('change', update);
    return () => media.removeEventListener('change', update);
  }, []);
  const [draft, updateDraft] = useState(() => emptyComposerDraft(sessionId));
  const input = draft.text;
  // Native composer text can survive navigation. An inherited draft stays
  // private until the editor is cleared, including incremental edits to it.
  const setInput = useCallback((value: string | ((previous: string) => string), caretAfter?: number) => {
    updateDraft(previous => {
      const text = typeof value === 'function' ? value(previous.text) : value;
      return editComposerDraft(previous, sessionId, text, caretAfter);
    });
  }, [sessionId]);
  const promptHistoryRef = useRef(new PromptHistory<Message>());
  const promptHistoryReading = useRef(false);
  const promptHistoryRevision = useRef(0);
  // Keeps the mobile composer expanded while the send button is pressed —
  // see lib/composerFocus. Without it the tap blurs the field, the toolbar
  // collapses and the button is `display:none` before its click is dispatched,
  // so the message is silently never sent.
  const toolbarHold = useComposerToolbarHold();
  useEffect(() => {
    promptHistoryRef.current.reset();
    promptHistoryRevision.current++;
  }, [sessionId]);
  // 组合期标记：仅用于 handleKeyDown 的守卫（菜单导航 / Enter 发送不得窃取
  // IME 候选窗的按键）。输入值本身始终受控同步，见 handleInput。
  const composingRef = useRef(false);
  const [busy, setBusyState] = useState(false);
  const [goalProgress, setGoalProgress] = useState<LiveGoalProgress | null>(null);
  const goalRef = useRef<LiveGoalProgress | null>(null);
  const goalRoundRef = useRef<string | null>(null);
  const [goalSampledAt, setGoalSampledAt] = useState(0);
  const [loopProgress, setLoopProgress] = useState<LiveLoopProgress | null>(null);
  const [loopSampledAt, setLoopSampledAt] = useState(0);
  // Mirror of `busy` in a ref so pushCommandNotice can read it synchronously
  // without a stale closure (refs always reflect the latest render value).
  const busyRef = useRef(false);
  busyRef.current = busy;
  // Only a confirmed cancellation in this view can offer a follow-up.
  // A normal completion also uses the wire reason "stopped".
  const [cancelledTurn, setCancelledTurn] = useState<{
    session: string; generation: number; sync: boolean;
  } | null>(null);
  function setBusy(next: boolean) {
    if (!next) {
      setModelPhase('waiting');
      setChatTurnMode(null);
    }
    if (next) setCancelledTurn(null);
    // SSE callbacks and composer events can occur before Preact commits the
    // next render. Keep the ref authoritative synchronously so an active
    // `/chat` turn cannot be mistaken for an idle direct-send window.
    busyRef.current = next;
    if (next) onExecutionState?.(true);
    setBusyState(next);
  }
  // 回合开始时刻（本 tab 主动 submit 时记录；live 恢复/重放不得重置），
  // 用于 min_duration 过滤与通知正文时长；终态事件计算后即清空。
  const turnStartedAtRef = useRef<number | null>(null);
  // 只有当前 tab 实际提交过回合，或从 /live 观察到 running=true，终态才有
  // 通知资格。初始/重连时重放的 idle state 不能伪装成一次新完成事件。
  const notificationTurnActiveRef = useRef(false);
  const recapTurn = useRef({ autonomous: false });
  const recapWait = useRef(new RecapWait(() => document.hidden));
  const recapAutonomy = useRef({ goal: false, loop: false });

  function observeTurnStart(autonomous = false) {
    notificationTurnActiveRef.current = true;
    turnStartedAtRef.current = Date.now();
    recapTurn.current = { autonomous };
    recapWait.current.turnEnded();
  }

  function finishAssistantTurn(
    session: string | null,
    stopReason: string | undefined,
    stats: TurnStats | undefined,
    autonomous = false,
  ) {
    setCancelledTurn(session && stopReason === 'cancelled'
      ? { session, generation: sessionGenerationRef.current, sync: syncRef.current }
      : null);
    const ts = Date.now();
    const turnId = stats?.turn_id;
    const recapKey = session && turnId && stopReason === 'stopped' && !autonomous
      && !recapTurn.current.autonomous && notificationTurnActiveRef.current
      // The last placeholder can belong to a steer that is about to become
      // the next turn. Wait for a terminal with an unambiguous assistant row.
      && (!syncRef.current || pendingSteersRef.current.length === 0)
      && messagesRef.current.filter(message => message.role === 'user').length >= RECAP_PROMPTS
      ? `${session}/${turnId}` : undefined;
    stampLastAssistantCompletion(ts, stopReason, session, recapKey, stats?.duration_ms);
    if (!recapKey || !session || !turnId) { recapWait.current.turnEnded(); return; }
    const generation = sessionGenerationRef.current;
    const left = () => activeIdRef.current !== session || generation !== sessionGenerationRef.current;
    recapWait.current.turnEnded(() => {
      if (left()) return;
      void getTurnRecap(session, turnId).then(text => {
        if (!text || left()) return;
        setMessages(current => current.map(message =>
          message.recapKey === recapKey ? { ...message, recap: text } : message));
      }).catch(() => {
        // An unavailable auxiliary result leaves the completed turn usable.
      });
    });
  }
  /** `/recap`: the same line under the last reply, now, whoever is looking. */
  async function recapNow() {
    const session = activeIdRef.current;
    const turnId = [...messagesRef.current].reverse().find(message => message.role === 'user' && message.turnId)?.turnId;
    if (busyRef.current) { pushCommandNotice(t('cmd.recap.afterTurn')); return; }
    if (!session || !turnId) { pushCommandNotice(t('cmd.recap.nothingYet')); return; }
    recapWait.current.turnEnded();
    const generation = sessionGenerationRef.current;
    const text = await getTurnRecap(session, turnId).catch(() => null);
    if (activeIdRef.current !== session || generation !== sessionGenerationRef.current || busyRef.current) return;
    if (!text) { pushCommandNotice(t('cmd.recap.failed')); return; }
    setMessages(current => {
      const at = current.map(message => message.role).lastIndexOf('assistant');
      return current.map((message, index) => index === at ? { ...message, recap: text } : message);
    });
  }
  function finishTurnNotification(info: {
    stopReason?: string;
    sessionId?: string;
    message?: string;
    durationMs?: number;
    dedupeKey?: string;
  }) {
    if (!notificationTurnActiveRef.current) return;
    const durationMs = info.durationMs ?? (
      turnStartedAtRef.current !== null ? Date.now() - turnStartedAtRef.current : undefined
    );
    notificationTurnActiveRef.current = false;
    turnStartedAtRef.current = null;
    maybeNotifyTurnFinished({ ...info, durationMs });
  }
  const [chatRecovery, setChatRecovery] = useState<ChatRecoveryState>('ready');
  const chatRecoveryRef = useRef<ChatRecoveryState>('ready');
  const chatRecoveryRevision = useRef(0);
  chatRecoveryRef.current = chatRecovery;
  const recoveryPolicy = chatRecoveryPolicy(chatRecovery);

  function transitionChatRecovery(event: ChatRecoveryEvent): ChatRecoveryState {
    const next = reduceChatRecovery(chatRecoveryRef.current, event);
    chatRecoveryRevision.current += 1;
    chatRecoveryRef.current = next;
    setChatRecovery(next);
    return next;
  }
  // Dispatch and runtime progress can overlap. An HTTP acknowledgement
  // releases only the dispatch guard, never a still-running compression.
  const compactCommandRef = useRef(false);
  const [commandSince, setCommandSince] = useState<number | null>(null);
  function setCompactCommand(active: boolean) {
    compactCommandRef.current = active;
    setCommandSince(active ? performance.now() : null);
  }
  const compactingRef = useRef(false);
  // AI 执行中输入的消息排队于此，待当前回合 done 后依次自动发送（对齐 VSCode 插件）。
  const [queued, setQueuedState] = useState<QueuedMessage[]>([]);
  const queuedRef = useRef(queued);
  queuedRef.current = queued;
  function setQueued(
    update: QueuedMessage[] | ((current: QueuedMessage[]) => QueuedMessage[]),
  ) {
    // SSE callbacks can run before Preact commits the next render. Keep the ref
    // authoritative synchronously so a reconnect snapshot cannot miss a just-
    // queued message and accidentally drain it under an unknown terminal.
    const next = typeof update === 'function' ? update(queuedRef.current) : update;
    queuedRef.current = next;
    setQueuedState(next);
  }
  const queueIdRef = useRef(0);
  // Inputs accepted by the live runtime as in-turn steers but not yet folded at
  // a kernel round boundary. Unlike `queued`, these already belong to the active
  // turn and must be recovered if that turn is cancelled before acknowledgement.
  // Issue #1909: what the shared live runtime holds to run after this turn
  // (every front end's, from `queue_changed`), and the words of the ones this
  // tab queued, to hand back to the composer if the runtime withdraws them
  // (kept across a reload of this tab).
  const [liveQueue, setLiveQueue] = useState<LiveQueuedItem[]>([]);
  const liveQueueRef = useRef(liveQueue);
  liveQueueRef.current = liveQueue;
  // Messages on their way to that queue: until it has them, leaving loses them.
  const [queueSending, setQueueSending] = useState(0);
  const [ownQueued] = useState(() => new OwnQueued(tabStorage()));
  // What the last hand-back put at the head of the composer: the next one goes
  // after it while it is still there (`handBackDraft`).
  const handedBackHeadRef = useRef('');
  // Withdrawals arrive one event per message, oldest first; restored one by
  // one each would land ahead of the last and reverse them. Gathered and put
  // back together, in queue order, at the `queue_changed` the runtime always
  // sends after a batch of them (or at a session switch).
  const withdrawnRef = useRef<{ text: string; images: ImageData[] }[]>([]);
  const [pendingSteers, setPendingSteersState] = useState<PendingLiveSteer[]>([]);
  const pendingSteersRef = useRef(pendingSteers);
  pendingSteersRef.current = pendingSteers;
  function setPendingSteers(
    update: PendingLiveSteer[] | ((current: PendingLiveSteer[]) => PendingLiveSteer[]),
  ) {
    const next = typeof update === 'function' ? update(pendingSteersRef.current) : update;
    pendingSteersRef.current = next;
    setPendingSteersState(next);
  }
  // What this tab sent last, by id: while a hook judges a message the model
  // does not have it yet, and a stop still hands it back.
  const sentRef = useRef(new Map<string, { text: string; images: ImageData[] }>());
  function rememberSent(id: string, sent: { text: string; images: ImageData[] }) {
    sentRef.current.set(id, sent);
    for (const old of [...sentRef.current.keys()].slice(0, -8)) sentRef.current.delete(old);
  }
  // The message a stop handed back, until the end of the turn it had opened.
  const withdrawnSendRef = useRef<{ text: string; images: ImageData[] } | null>(null);

  /** The model never got message `id`: it leaves the conversation, also on a
   *  page that did not send it. */
  function withdrawSend(id: string) {
    const own = sentRef.current.get(id);
    if (!own && replies.current?.id !== id) return;
    sentRef.current.delete(id);
    pendingSelfEchoRef.current = pendingSelfEchoRef.current.filter((pending) => pending.id !== id);
    setPendingSteers((pending) => pending.filter((item) => item.id !== id));
    if (replies.current?.id === id) replies.finish();
    setMessages((prev) => withoutSend(prev, id));
    withdrawnSendRef.current = own ?? { text: '', images: [] };
    if (!busyRef.current) returnWithdrawnSend();
  }

  /** Its words go back to the composer, ahead of what was written after them,
   *  and there is nothing to continue. */
  function returnWithdrawnSend(after = '') {
    const back = withdrawnSendRef.current;
    if (!back) return;
    withdrawnSendRef.current = null;
    setCancelledTurn(null);
    setTurnStats(null);
    if (!back.text && !back.images.length) return;
    restoreDraft(back.text, back.images);
    // Queued messages are handed back later and are newer.
    handedBackHeadRef.current = [back.text, after].filter(Boolean).join('\n');
  }

  function restorePendingSteers(includeSubmitting = true): string {
    const pending = pendingSteersRef.current.filter(
      (item) => includeSubmitting || item.confirmed,
    );
    if (pending.length === 0) return '';
    const draft = pendingSteersToDraft(pending);
    const pendingIds = new Set(pending.map((item) => item.id));
    replies.flush();
    const continuingId = busyRef.current ? replies.current?.id : undefined;
    setMessages(current => withoutPendingInputs(current, pendingIds, continuingId));
    setInput((current) => [draft.text, current].filter(Boolean).join('\n'));
    restoreImages(draft.images);
    setPendingSteers((current) => current.filter((item) => !pendingIds.has(item.id)));
    pushCommandNotice(t('chat.steerRecovered'));
    return draft.text;
  }
  const [tokens, setTokens] = useState<TokenUsage | null>(null);
  const [runtimeCompression, setCompression] = useState<{ since: number; utilization?: number } | null>(null);
  const compression = runtimeCompression ?? (commandSince === null ? null : { since: commandSince, utilization: undefined });
  const compacting = compression !== null;
  function setCompacting(active: boolean, elapsedMs = 0, utilization?: number) {
    compactingRef.current = active;
    setCompression(active ? { since: performance.now() - elapsedMs, utilization } : null);
  }
  // Said beside the progress when Enter is refused, so the kept draft is explained.
  const [sendHeld, setSendHeld] = useState(false);
  useEffect(() => { if (!compacting) setSendHeld(false); }, [compacting]);
  function heldByCompaction(): boolean {
    const held = compactCommandRef.current || compactingRef.current;
    if (held) setSendHeld(true);
    return held;
  }
  const [modelPhase, setModelPhase] = useState<'waiting' | 'replying' | 'retrying'>('waiting');
  const summaryCountRef = useRef<number | null>(null);
  function resetSummaryCount() {
    summaryCountRef.current = null;
  }
  function updateSummaryCount(count?: number, record = false) {
    const next = nextContextSummary(summaryCountRef.current, count, record);
    summaryCountRef.current = next.count;
    if (next.notice) pushCommandNotice(t('context.summaryRecorded', { count: next.count! }), true);
  }

  const [processExpanded, setProcessExpanded] = useState<Record<string, ProcessChoice>>({});
  const processDetail = useProcessDetail();
  const processChoice = (key: string) => processExpanded[key] ?? processDetail === 'detailed';
  // Read when a turn ends, by a stream older than the last change of the setting.
  const stepsListed = useRef(false);
  stepsListed.current = processDetail === 'detailed';
  const processReadIntent = useRef(false);
  const [turnStats, setTurnStats] = useState<TurnStats | null>(null);
  const [historyHint, setHistoryHint] = useState<string | null>(null);
  // Auxiliary persistence failures belong to application chrome, not the
  // assistant transcript. Replacing this value also deduplicates repeated
  // failures for the same session/path.
  const [persistenceWarning, setPersistenceWarning] = useState<string | null>(null);
  // The first read is independent of older-page errors and /chat/active discovery.
  const [initialHistory, setInitialHistory] = useState<InitialHistoryState>(
    sessionId ? 'metadata' : 'ready',
  );
  // Metadata can fail to resolve (deleted session, transient resolve failure):
  // bound the loading skeleton instead of leaving it up forever.
  const metadataUnresolved = initialHistory === 'metadata' && sessionId !== null
    && !(activeSession && activeSession.id === sessionId && activeSession.project_hash);
  const [metadataTimedOut, setMetadataTimedOut] = useState(false);
  useEffect(() => {
    if (!metadataUnresolved || restoring) {
      setMetadataTimedOut(false);
      return;
    }
    const timer = window.setTimeout(() => setMetadataTimedOut(true), 3000);
    return () => window.clearTimeout(timer);
  }, [metadataUnresolved, restoring]);
  const metadataUnavailable = metadataUnresolved && !restoring && metadataTimedOut;
  const [provider, setProvider] = useState<string | null>(null);
  const [reasoningEffort, setReasoningEffort] = useState<{
    provider: string;
    effort: string | null;
  } | null>(null);
  const providerRef = useRef<string | null>(null);
  const confirmedProviderRef = useRef<string | null>(null);
  const providerIntentRef = useRef(0);
  const [currentTurnModel, setCurrentTurnModel] = useState<RuntimeModelIdentity | null>(null);
  const currentTurnModelRef = useRef<RuntimeModelIdentity | null>(null);
  const modelSwitchRequest = useRef(0);
  const latestProviderSelectionRef = useRef<string | null>(null);
  const defaultModelSaveRef = useRef<Promise<void>>(Promise.resolve());
  const liveProviderQueueRef = useRef<Promise<void>>(Promise.resolve());
  const [modelNotice, setModelNotice] = useState('');
  useEffect(() => {
    if (!modelNotice) return;
    const timer = window.setTimeout(() => setModelNotice(''), 5000);
    return () => clearTimeout(timer);
  }, [modelNotice]);
  const prePlanModel = useRef<{model:string;reasoning_effort:string|null}|null>(null);
  const providerPinnedRef = useRef(false);
  const [runtimeModel, setRuntimeModel] = useState<RuntimeModelIdentity | null>(null);
  const runtimeModelRef = useRef<RuntimeModelIdentity | null>(null);
  function rememberRuntimeModel(identity: RuntimeModelIdentity | null) {
    if (runtimeModelRef.current?.provider !== identity?.provider || runtimeModelRef.current?.model !== identity?.model) {
      setReasoningEffort(current => current?.provider === identity?.provider ? current : null);
    }
    runtimeModelRef.current = identity;
    setRuntimeModel(identity);
  }
  const followDefaultProvider = useCallback((name: string) => {
    if (mayFollowModelDefault(providerPinnedRef.current, runtimeModelRef.current, syncRef.current || busyRef.current)) {
      providerRef.current = name;
      confirmedProviderRef.current = name;
      setProvider(name);
    }
  }, []);
  /** What the model button last heard from the daemon; `null` before that. */
  const modelsRef = useRef<ModelInfo[] | null>(null);
  const keepModels = useCallback((models: ModelInfo[]) => { modelsRef.current = models; }, []);
  const [modelMenu, setModelMenu] = useState<{ query: string } | null>(null);
  const modelMenuOpened = useCallback(() => setModelMenu(null), []);
  const [modeState, setModeState] = useState(() => initModeState('build'));
  // A queued prompt may have frozen a different mode. Show that turn's
  // actual approval mode without changing the selection for future prompts.
  const [chatTurnMode, setChatTurnMode] = useState<ApprovalMode | null>(null);
  const [modeRequests] = useState(() => new ModeRequests());
  const liveMode = useRef<{ generation: number; mode: ApprovalMode } | null>(null);

  function observeLiveMode(mode: ApprovalMode) {
    liveMode.current = { generation: sessionGenerationRef.current, mode };
    setModeState(state => state.pendingMode
      ? { ...state, confirmedMode: mode }
      : initModeState(mode));
  }
  const [showFilePicker, setShowFilePicker] = useState(false);
  const [attachments, setAttachments] = useState<DraftAttachment<ImageData>[]>([]);
  const pendingImages = useMemo(() => attachments.map(entry => entry.value), [attachments]);
  function restoreImages(images: ImageData[]) {
    const restored = draftAttachments(images, sessionId);
    setAttachments(current => [...restored, ...current]);
  }
  const [relayWaiting, setRelayWaiting] = useState(false);
  const [relaySessionMissing, setRelaySessionMissing] = useState(false);
  const [attachError, setAttachError] = useState<string | null>(null);
  const [hooksOpen, setHooksOpen] = useState(false);
  const [slashOpen, setSlashOpen] = useState(false);
  const { items: slashSkills, loading: slashLoading, failed: slashFailed, error: slashError } = useSkills(slashOpen);
  const [slashQuery, setSlashQuery] = useState('');
  const [slashIndex, setSlashIndex] = useState(0);
  // The /skills command opens a pure skills browser (no commands). Set while that
  // browser is showing; cleared as soon as the user types (normal mixed filtering).
  const [slashSkillsOnly, setSlashSkillsOnly] = useState(false);
  const [atOpen, setAtOpen] = useState(false);
  const [atKind, setAtKind] = useState<'files' | 'sessions'>('files');
  const [atSessions, setAtSessions] = useState<SessionMetaWithProject[]>([]);
  const [atSessionsFor, setAtSessionsFor] = useState<string | null>(null);
  const [atSessionError, setAtSessionError] = useState(false);
  const [atQuery, setAtQuery] = useState('');
  const [atIndex, setAtIndex] = useState(0);
  const [atItems, setAtItems] = useState<{ name: string; is_dir: boolean }[]>([]);
  const [atLoading, setAtLoading] = useState(false);
  // Cross-level `@`-mention search results (recursive, gitignore-aware) from
  // `/fs/search`. Populated only when the token has a filter word; drill-down
  // (empty filter) keeps using `atItems` from `/fs/list`. `path` is the full
  // scope-prefixed relative/absolute path, forward-slashed, dirs suffixed `/`.
  const [atSearchItems, setAtSearchItems] = useState<{ path: string; is_dir: boolean }[]>([]);
  // The `@` token these results belong to. Comparing it to the live `atQuery`
  // tells us whether `atSearchItems` is stale (results not yet in for the current
  // keystroke) — that derived "stale" flag drives the loading state, so there is
  // NO separate search-loading boolean to get wedged, and no one-frame flash of a
  // previous query's rows before the debounced fetch lands.
  const [atSearchFor, setAtSearchFor] = useState<string | null>(null);
  const [sync, setSync] = useState<boolean>(() => {
    try { return new URLSearchParams(location.search).get('sync') === '1'; } catch { return false; }
  });
  // A live connection has no conversation verdict until its first snapshot.
  // Retain this across reconnects so an already rendered conversation stays put.
  const [liveSnapshotReady, setLiveSnapshotReady] = useState(false);
  useEffect(() => { if (!sync) { setGoalProgress(null); setLoopProgress(null); } }, [sync]);
  // A late switch reply must not revive a stream after explicit detach.
  const syncEpoch = useRef(0);
  const syncRef = useRef(sync);
  useLayoutEffect(() => setModelNotice(''), [sessionId, sync]);
  syncRef.current = sync;
  // Whether the session shown is the one the embedded terminal shows. Null:
  // no terminal, or not known before the first snapshot.
  const [terminalView, setTerminalView] = useState<'here' | 'beside' | null>(null);
  useLayoutEffect(() => {
    if (!sync) setTerminalView(null);
    terminalFollow().set(sync && terminalView === 'here');
  }, [sync, terminalView]);
  useEffect(() => () => terminalFollow().set(false), []);
  // Beside the terminal a page is live, but on its own.
  const synced = sync && terminalView !== 'beside';
  useLayoutEffect(() => {
    rememberRuntimeModel(null);
    // A selection made in standalone chat is not a pending shared-runtime switch.
    if (sync) providerPinnedRef.current = false;
  }, [sync]);
  // Pending live-session permission request (shown as PermissionCard, calls /live/permission).
  // Kept separate from the non-sync `onPermission` prop so the /chat path is untouched.
  const [liveApprovals, setLiveApprovals] = useState<Extract<LiveWireEvent, { type: 'permission_request' }>[]>([]);
  const livePending = liveApprovals[0];
  // Pending structured input from either transport. The event's optional session_id
  // selects `/chat/user-input`; live requests answer the bound `/live` runtime.
  const userInputVersionRef = useRef(0);
  const [userInputReq, setUserInputReq] = useState<(RoutedUserInputRequest & { viewKey: number }) | null>(null);
  const [policyIntervention, setPolicyIntervention] = useState<PolicyInterventionEvent | null>(null);
  const [todoItems, setTodoItems] = useState<TodoItem[]>([]);
  const [todoSourceRevision, setTodoSourceRevision] = useState(0);
  const [todoPreview, setTodoPreview] = useState<TodoItem[] | null>(null);
  const [todoPanelVisible, setTodoPanelVisibleState] = useState(false);
  const todoPanelVisibleRef = useRef(false);
  // An undo is not a run: nothing else says the context use beside it changed.
  const [undoRevision, setUndoRevision] = useState(0);
  useEffect(() => {
    onConversationInfo?.({ sessionId, provider, undoRevision, todos: todoPanelVisible ? todoPreview ?? todoItems : [] });
  }, [sessionId, provider, undoRevision, todoPanelVisible, todoPreview, todoItems]);
  const todoVisibilityCacheRef = useRef<Map<string, boolean>>(new Map());
  const todoItemsRef = useRef<TodoItem[]>([]);
  const todoCacheRef = useRef<Map<string, TodoItem[]>>(new Map());
  const todoBatchRef = useRef<{
    base: TodoItem[];
    calls: TodoProjectionCall[];
    visibleBase: boolean;
  }>({
    base: [],
    calls: [],
    visibleBase: false,
  });
  const abortRef = useRef<AbortController | null>(null);
  const requestIdRef = useRef<string | null>(null);
  const liveAbortRef = useRef<AbortController | null>(null);
  const [liveTurnRevision, setLiveTurnRevision] = useState(0);
  const liveLifecycleRef = useRef(createLiveLifecycleState());
  // Wall-clock of the last byte received on the /live stream (any event OR the
  // 15s keepalive ping). A watchdog reconnects when this goes stale, catching
  // silently-dead half-open connections after long idle.
  const lastLiveActivityRef = useRef<number>(Date.now());
  // Pending reconnect backoff timer, so teardown can cancel it.
  const reconnectTimerRef = useRef<number | null>(null);
  // Scroll container + "am I at the bottom?" tracking. Auto-follow during streaming
  // ONLY while the user is at the bottom; scrolling up releases the follow so history
  // stays put. A ref (not state) avoids re-rendering on every scroll event.
  const scrollRef = useRef<HTMLDivElement>(null);
  const turnAnchorRef = useRef<string | null>(null);
  const positionedTurnRef = useRef<string | null>(null);
  const atBottomRef = useRef(true);
  const timelineScrollRef = useRef(0);
  const timelineScrollbarDragRef = useRef(false);
  const timelineIgnoreScrollRef = useRef(0);
  const timelineTouchRef = useRef<number | null>(null);
  const timelineAnchorRef = useRef<{ index: number; top: number; start: number | null; before: boolean } | null>(null);
  /** Where the page itself put the reader after bringing in another one. */
  const timelinePlacedRef = useRef<number | null>(null);
  const [activeNavIndex, setActiveNavIndex] = useState(0);
  const [navHighlight, setNavHighlight] = useState<number | null>(null);
  const navFlashTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const navScrollIntent = useRef(createTurnNavigationIntent());
  const [historyTarget, setHistoryTarget] = useState<{ turnId: number; request: number; scope: string } | null>(null);
  const [activeHistoryTurn, setActiveHistoryTurn] = useState<number | null>(null);
  const [historyReset, setHistoryReset] = useState(0);
  const [historyDisplay, setHistoryDisplay] = useState({ active: false, showLive: true, liveStart: 0 });

  const scrollRestorationRef = useRef<ReturnType<typeof createScrollRestoration> | null>(null);
  const [showJumpBtn, setShowJumpBtn] = useState(false);
  const moreBelow = useRef<() => boolean>(() => true);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const [coarsePointer, setCoarsePointer] = useState(hasCoarsePointer);
  const slashRef = useRef<HTMLDivElement>(null);
  const atRef = useRef<HTMLDivElement>(null);
  // 当前 Chat 正在显示的会话 id。用于区分「外部切换会话(需重置+加载历史)」
  // 与「本次新建会话首条消息完成后自己拿到的 id(不应重置)」。
  const activeIdRef = useRef<string | null>(null);
  // A URL session starts out indistinguishable from a blank chat until its id
  // resolves. Keep the draft through that lookup and the render before the
  // switch effect starts /chat/active. The transcript itself need not be ready.
  const awaitingSession = restoring || activeIdRef.current !== sessionId;
  // Distinguish async work from A -> B -> A session switches. Comparing only
  // the session id would let the first A's late active-check/cancel result
  // mutate the replacement A view.
  const sessionGenerationRef = useRef(0);
  const [replies] = useState(() => new ReplyStream(
    () => syncRef.current ? liveAbortRef.current?.signal : sessionGenerationRef.current,
    (id, text) => setMessages(current => appendReplyText(current, id, text)),
  ));
  const renderedSessionIdRef = useRef(sessionId);
  if (renderedSessionIdRef.current !== sessionId) {
    // Advance during render, before a passive effect can abort the old reader.
    // An accepted first-turn `done` pre-binds activeIdRef to its new id, so that
    // normal null -> canonical-id prop update does not invalidate its own tail.
    if (activeIdRef.current !== sessionId) sessionGenerationRef.current += 1;
    serverHistoryRequest.current?.abort();
    renderedSessionIdRef.current = sessionId;
  }
  const [pluginCatalog, setPluginCatalog] = useState<{session: string; sync: boolean; menu?:string | null; commands: PluginCommand[]} | null>(null);
  const selectedPlugin = useRef<{session: string; sync: boolean; generation: number; command: PluginCommand} | null>(null);
  const [submissionSnapshot, setSubmissionSnapshot] = useState<{
    session:string; sync:boolean; generation:number; name?:string; acceptsAttachments?:boolean; draft:ComposerDraft; attachmentIds:string[];
  } | null>(null);
  const idleMenu = useRef<string | null>(null);
  const menuRun = useRef<{session:string; menu:string; controller:AbortController; refreshHistory:boolean} | null>(null);
  const [menuPrompts, setMenuPrompts] = useState<MenuPrompt[]>([]);
  function cancelMenuRun() {
    const run = menuRun.current;
    if (!run) return;
    menuRun.current = null;
    run.controller.abort();
    void queueMenuChange(run.session, signal => closePluginCommandMenu(run.session, run.menu,signal)).catch(() => {}).finally(() => notifyChatRuntimeChanged(run.session));
    setMenuPrompts([]);
  }
  useEffect(() => {
    setSubmissionSnapshot(null);
    return () => cancelMenuRun();
  }, [sessionId, sync]);
  const wantsIdleMenu = !sync && !busy && !menuRun.current && (slashOpen || Boolean(selectedPlugin.current?.command.name && selectedPlugin.current.command.name === parseSlashCommand(input)?.name));
  useEffect(() => {
    setPluginCatalog(null);
    if (!sessionId || (!sync && !busy && !wantsIdleMenu)) return;
    const controller = new AbortController();
    let menu: string | null = null;
    const load = async (signal:AbortSignal) => {
      if (wantsIdleMenu) {
        if (controller.signal.aborted) return;
        const result = await openPluginCommandMenu(sessionId, modeState.confirmedMode,signal);
        menu = result.menu_id;
        if (controller.signal.aborted) {
          if (menu) await closePluginCommandMenu(sessionId, menu,signal);
          return;
        }
        idleMenu.current = menu;
        if (menu) notifyChatRuntimeChanged(sessionId);
        setPluginCatalog({session: sessionId, sync, menu, commands: result.commands});
      } else {
        const commands = await listPluginCommands(sessionId, controller.signal, sync);
        if (!controller.signal.aborted) setPluginCatalog({session: sessionId, sync, commands});
      }
    };
    const loading = wantsIdleMenu ? queueMenuChange(sessionId,load) : load(controller.signal);
    void loading.catch(() => { if (!controller.signal.aborted) setPluginCatalog(null); });
    return () => {
      controller.abort();
      if (menu && idleMenu.current === menu) {
        idleMenu.current = null;
        const retired = menu;
        void queueMenuChange(sessionId, signal => closePluginCommandMenu(sessionId, retired,signal)).catch(() => {}).finally(() => notifyChatRuntimeChanged(sessionId));
      }
    };
  }, [sessionId, sync, busy, wantsIdleMenu, modeState.confirmedMode, sync || busy ? slashOpen : false]);
  const browserCatalog = useDshBrowserCatalog();
  const isCard = useIsToolCard(sessionId);
  const [popup, setPopup] = useState<(CommandOverlay & {draft:ComposerDraft; session:string; sync:boolean; generation:number; command:PluginCommand}) | null>(null);
  const activePopup = popup && popup.draft === draft && popup.session === sessionId && popup.sync === sync &&
    !attachments.length && popup.generation === sessionGenerationRef.current &&
    browserCatalog?.entries.some(entry => entry.assets === popup.assets && entry.decorations.includes(popup.name)) ? popup : undefined;
  const popupRef = useRef(activePopup);
  popupRef.current = activePopup;
  useEffect(() => { if (popup && !activePopup) setPopup(null); }, [popup,activePopup]);
  const watchAssets = browserCatalog?.session === sessionId ? browserCatalog?.entries[0]?.assets : undefined;
  const watchedMenu = pluginCatalog?.menu;
  const catalogReady = pluginCatalog?.session === sessionId && pluginCatalog?.sync === sync;
  useEffect(() => {
    if (!slashOpen || !catalogReady || !sessionId || !watchAssets?.generation || !watchAssets.digest) return;
    const controller = new AbortController();
    const binding = {session:sessionId, generation:watchAssets.generation, packageName:watchAssets.name, digest:watchAssets.digest};
    async function refreshOpenMenu() {
      let after: number | null = null;
      while (!controller.signal.aborted) {
        const revision = await callDshBrowserCommand(binding,{method:'watch',after},controller.signal);
        if (typeof revision !== 'number' || !Number.isSafeInteger(revision)) throw Error('Invalid command catalog revision');
        if (revision === after) continue;
        after = revision;
        const commands = await listPluginCommands(binding.session,controller.signal,sync,watchedMenu);
        if (!controller.signal.aborted) setPluginCatalog({session:binding.session,sync,menu:watchedMenu,commands});
      }
    }
    void refreshOpenMenu().catch(() => {
      // Reopening the menu re-reads the catalog. Execution validates the selected instance.
    });
    return () => controller.abort();
  }, [slashOpen, catalogReady, sessionId, sync, watchAssets, watchedMenu]);
  const pluginCommands = pluginCatalog?.sync === sync && pluginCatalog.session === sessionId ? pluginCatalog.commands : [];
  const slashItems = buildSlashMenuItems(FRONTEND_COMMANDS, slashSkills ?? [], slashQuery, t as (k: string) => string, slashSkillsOnly, pluginCommands);
  // 已为哪个 sessionId 触发过历史加载（或它是本 Chat 自建的会话）。用于避免
  // project_hash 迟到（刷新后由 App 异步回填）导致的重复加载 / 覆盖当前对话。
  const loadedForRef = useRef<string | null>(null);
  // If a switch receipt is lost, only a matching snapshot can release the
  // existing history and detached-chat checks for that switch.
  const relaySwitchRef = useRef<{ id: string; resolve: (accepted: boolean) => void } | null>(null);
  function finishRelaySwitch(id?: string) {
    const pending = relaySwitchRef.current;
    relaySwitchRef.current = null;
    pending?.resolve(pending.id === id);
  }
  const switchReadyRef = useRef<{ id: string; generation: number; ready: Promise<boolean> } | null>(null);
  const historyAbortRef = useRef<AbortController | null>(null);
  /** The first message sent while the conversation was still being read: what
   *  the read brings goes above it (`turnAnchorId`). */
  const historyTailRef = useRef<string | null>(null);
  function cancelInitialHistory() {
    historyAbortRef.current?.abort();
    historyTailRef.current = null;
    setInitialHistory('ready');
  }
  useEffect(() => () => { historyAbortRef.current?.abort(); serverHistoryRequest.current?.abort(); }, []);
  // Cache of session messages, used to preserve in-progress streaming turns when switching sessions.
  const messageCacheRef = useRef<Map<string, Message[]>>(new Map());
  const messageCacheCountRef = useRef<Map<string, number>>(new Map());
  // Carry navigation feedback across rollback/fork id changes. Render it outside
  // transcript state so history replacement cannot erase it.
  const noticeAfterSwitchRef = useRef<{ sessionId: string; text: string } | null>(null);
  const [sessionSwitchNotice, setSessionSwitchNotice] = useState<string | null>(null);
  const [switchRetryTarget, setSwitchRetryTarget] = useState<string | null>(null);
  const liveSessionObservationRef = useRef(0);
  // Mirror of messages state to read the latest value without dependency tracking.
  const messagesRef = useRef<Message[]>([]);
  useEffect(() => {
    messagesRef.current = messages;
  }, [messages]);
  useEffect(() => {
    if (typeof window.matchMedia !== 'function') return;
    const media = window.matchMedia('(pointer: coarse)');
    const update = () => setCoarsePointer(media.matches);
    update();
    media.addEventListener?.('change', update);
    return () => media.removeEventListener?.('change', update);
  }, []);
  // 实时（/live）总线对应的会话 id（来自 snapshot）。用于门控实时事件：仅当用户当前
  // 查看的就是这个实时会话时才把输出渲染进画布——否则用户从侧栏打开了别的历史会话，
  // 实时输出会串进错误页面、且刷新即消失（刷新会按真实会话重载）。
  const liveSessionIdRef = useRef<string | null>(null);
  /** This page left the stream's session with a turn under way, or let its
   *  events pass while another was shown: the canvas misses part of it. */
  const liveGapRef = useRef(false);
  // 是否已为「当前会话」上报过乐观侧栏条目。每次切换/新建会话时复位，
  // 避免同一会话第二条消息（尤其 sync 路径本地不落消息）重复上报、改写标题。
  const optimisticFiredRef = useRef(false);
  // Sync path: text of a message THIS tab just optimistically appended (so the
  // view leaves the "new conversation" landing page instantly instead of waiting
  // for the server `user` echo, which only arrives after VL preprocessing). The
  // matching self-echo is deduped in the `user` case so we don't render it twice.
  // Turns are serialized (hub `turn_active`), so the next `user` echo after a send
  // is this tab's own; a peer's message (different text, or after the ref clears)
  // still appends normally.
  // `dropped`: a snapshot replaced the conversation before the echo came, and
  // with it the bubble shown on send, so the echo has to put the message back.
  const pendingSelfEchoRef = useRef<Array<{ id: string; text: string; dropped?: boolean }>>([]);
  // Artifact (code block) streaming: the daemon's ArtifactDetector strips fenced
  // code blocks from TextDelta and emits them as artifact_start / content / end.
  // Whether the code so far stops mid-line, so the closing fence needs its own.
  const artifactLineOpenRef = useRef(false);
  const todoTitlesRef = useRef<TodoTitles>(new Map());
  const pendingTodoCallsRef = useRef<Map<string, { name: string; args: string }>>(new Map());

  function setTodoPanelVisible(visible: boolean, persist = true) {
    todoPanelVisibleRef.current = visible;
    setTodoPanelVisibleState(visible);
    const activeId = activeIdRef.current;
    if (persist && activeId) cacheSession(todoVisibilityCacheRef.current, activeId, visible);
  }

  function replaceTodoItems(items: readonly TodoItem[], persist = true) {
    const next = items.map((item) => ({ ...item }));
    todoItemsRef.current = next;
    setTodoItems(next);
    const activeId = activeIdRef.current;
    if (persist && activeId) cacheSession(todoCacheRef.current, activeId, next);
    todoTitlesRef.current = new Map(next.map((item, index) => [index + 1, item.content]));
  }

  function resetTodoBatch(clearCommitted: boolean, persistClear = true) {
    todoBatchRef.current = {
      base: [],
      calls: [],
      visibleBase: clearCommitted ? false : todoPanelVisibleRef.current,
    };
    pendingTodoCallsRef.current.clear();
    setTodoPreview(null);
    if (clearCommitted) {
      replaceTodoItems([], persistClear);
      setTodoPanelVisible(false, persistClear);
    }
  }

  function stageTodoCall(id: string, name: string, args: string) {
    if (!isTodoTool(name)) return;
    const batch = todoBatchRef.current;
    if (batch.calls.length === 0) {
      batch.base = todoItemsRef.current.map((item) => ({ ...item }));
      batch.visibleBase = todoPanelVisibleRef.current;
    }
    if (!batch.calls.some((call) => call.id === id)) {
      batch.calls.push({ id, name, args });
    }
    const projected = projectTodoCalls(batch.base, batch.calls);
    setTodoPanelVisible(projected.hasApplicable ? true : batch.visibleBase);
    setTodoPreview(projected.hasUnresolved ? projected.preview : null);
  }

  function settleTodoCall(id: string, success: boolean) {
    const batch = todoBatchRef.current;
    const call = batch.calls.find((candidate) => candidate.id === id);
    if (!call) return;
    call.success = success;
    const projected = projectTodoCalls(batch.base, batch.calls);
    setTodoPanelVisible(projected.hasApplicable ? true : batch.visibleBase);
    replaceTodoItems(projected.committed);
    if (projected.hasUnresolved) {
      setTodoPreview(projected.preview);
    } else {
      todoBatchRef.current = {
        base: projected.committed,
        calls: [],
        visibleBase: todoPanelVisibleRef.current,
      };
      setTodoPreview(null);
    }
  }

  function finishTodoTurn() {
    const batch = todoBatchRef.current;
    if (batch.calls.length > 0) {
      replaceTodoItems(projectTodoCalls(batch.base, batch.calls).committed);
    }
    resetTodoBatch(false);
  }

  function restoreTodoTitles(messages: Message[]) {
    todoTitlesRef.current.clear();
    resetTodoBatch(false);
    let restoredItems: TodoItem[] = [];
    for (const message of messages) {
      for (const part of message.parts) {
        if (part.kind === 'tool' && part.tool.status === 'done') {
          commitTodoCall(part.tool.name, part.tool.args, todoTitlesRef.current);
          restoredItems = applyTodoCall(restoredItems, part.tool.name, part.tool.args);
        }
      }
    }
    replaceTodoItems(restoredItems);
    let restoredVisible = false;
    let visibilityItems: TodoItem[] = [];
    for (const message of messages) {
      if (message.role === 'user') {
        restoredVisible = reduceTodoPanelVisibility(restoredVisible, {
          type: 'user_input', hasOpenItems: visibilityItems.some((item) => item.status !== 'completed'),
        });
      }
      for (const part of message.parts) {
        if (part.kind === 'tool' && part.tool.status === 'done' && isTodoTool(part.tool.name)) {
          const projected = projectTodoCalls(visibilityItems, [{
            id: part.tool.id,
            name: part.tool.name,
            args: part.tool.args,
            success: true,
          }]);
          visibilityItems = projected.committed;
          if (projected.hasApplicable) restoredVisible = true;
        }
      }
    }
    setTodoPanelVisible(restoredVisible);
  }

  // 切换/恢复会话时重置画布并加载历史。依赖 project_hash：刷新后 sessionId 先于
  // 元数据就绪，此时只显示加载骨架；待 App 从会话列表回填 project_hash，本 effect 因
  // 依赖变化重跑，再真正拉取历史。
  useEffect(() => {
    // 会话 id 变化（外部切换 / 新建按钮）才重置画布。本 Chat 自建会话首条消息完成后
    // sessionId 变成自己的 id（activeIdRef 已同步），不重置，以免清空刚看到的对话。
    if (sessionId !== activeIdRef.current) {
      setCurrentTurnModel(null);
      currentTurnModelRef.current = null;
      modelSwitchRequest.current++;
      const switchGeneration = sessionGenerationRef.current;
      const prevId = activeIdRef.current;
      const liveSwitch = liveSessionSwitchDisposition(
        liveLifecycleRef.current.running || busyRef.current,
      );
      // Existing sessions can move to the background; the runtime owner
      // decides whether interactions or reconfiguration prevent handover.
      if (syncRef.current && !sessionId && !liveSwitch.allowed) {
        if (prevId) onSessionId(prevId);
        setSessionSwitchNotice(t('browse.switchBusy'));
        return;
      }
      // A correlated steer still belongs to the session being left. Recover it
      // while that session is authoritative and reject this switch once; moving
      // the draft after `activeIdRef` changes would leak it into another chat.
      if (pendingSteersRef.current.length > 0) {
        const pendingOwnerId = prevId ?? liveSessionIdRef.current;
        if (pendingOwnerId) {
          restorePendingSteers();
          onSessionId(pendingOwnerId);
          return;
        }
      }
      replies.discard();
      if (syncRef.current && prevId && prevId === liveSessionIdRef.current && !liveSwitch.allowed) liveGapRef.current = true;
      const detachedRequestId = requestIdRef.current;
      const detachedController = abortRef.current;
      if (prevId && messagesRef.current.length > 0) {
        cacheSession(messageCacheCountRef.current, prevId, messagesRef.current.length);
        cacheSession(messageCacheRef.current, prevId, messagesRef.current.slice(residentStart(messagesRef.current, limits.resident, limits.residentBytes)).filter(message => !message.archiveKey));
      }

      finishRelaySwitch();
      // With a terminal the session left keeps its runtime, and its queue.
      if (syncRef.current && terminalView !== null) ownQueued.leave();
      historyAbortRef.current?.abort();
      historyTailRef.current = null;
      activeIdRef.current = sessionId;
      todoTitlesRef.current.clear();
      resetTodoBatch(true, false);
      providerPinnedRef.current = false;
      rememberRuntimeModel(null);
      loadedForRef.current = null;
      optimisticFiredRef.current = false;
      pendingSelfEchoRef.current = [];
      sentRef.current.clear();
      withdrawnSendRef.current = null;
      // An existing session stays send-locked until `/chat/active` proves it
      // has no detached operation. Its canonical id is already a safe stop
      // alias, including while the discovery request is pending or unavailable.
      requestIdRef.current = sessionId;
      abortRef.current = null;
      transitionChatRecovery({ type: 'session_switch', hasSession: sessionId !== null });
      // A canonical alias discovered through /chat/active or a rejected send
      // can belong to another tab. Only cancel our own request on navigation.
      if (!syncRef.current && detachedRequestId && detachedRequestId !== prevId) {
        const cancellation = detachedController
          ? cancelDetachedChat(detachedRequestId, detachedController)
          : stopChat(detachedRequestId);
        void cancellation.catch((error) => {
          // A -> B -> A can reuse an id. Generation, not id equality, keeps a
          // late cancellation failure out of the replacement view.
          if (sessionGenerationRef.current === switchGeneration) {
            pushCommandNotice(t('chat.cancelFailed', { error: String(error) }));
          }
        });
      } else if (!syncRef.current) {
        detachedController?.abort();
      }
      liveLifecycleRef.current = createLiveLifecycleState();
      notificationTurnActiveRef.current = false;
      turnStartedAtRef.current = null;
      disposeNotifications();
      setBusy(false);
      // Only this page has them, and the session left cannot take them now.
      const queueLeft = returnQueued();
      setLiveApprovals([]);
      setUserInputReq(null);
      setPolicyIntervention(null);
      onPermissionResolved?.(null);

      openAtLatest();
      const cached = sessionId ? messageCacheRef.current.get(sessionId) : undefined;
      if (cached && cached.length > 0) {
        const cachedTodos = sessionId ? todoCacheRef.current.get(sessionId) : undefined;
        const cachedTodoVisibility = sessionId
          ? todoVisibilityCacheRef.current.get(sessionId)
          : undefined;
        restoreTodoTitles(cached);
        if (cachedTodos) replaceTodoItems(cachedTodos);
        if (cachedTodoVisibility !== undefined) setTodoPanelVisible(cachedTodoVisibility);
        setMessages(cached);
      } else {
        setMessages([]);
      }
      const carried = noticeAfterSwitchRef.current?.sessionId === sessionId
        ? noticeAfterSwitchRef.current.text : null;
      noticeAfterSwitchRef.current = null;
      // A new chat is blank first and has its id a moment later: still the same move.
      setSessionSwitchNotice(current => carried ?? (queueLeft ? t('chat.queueLeft')
        : prevId === null && current === t('chat.queueLeft') ? current : null));
      if (carried !== t('browse.switchBusy')) setSwitchRetryTarget(null);

      // bot review P2: 切换会话时重置搜索状态,避免残留关键词过滤新会话、matchIdx 超界致计数错乱。
      setSearch('');
      setMatchIdx(0);
      setTokens(null);
      resetSummaryCount();
      setCompactCommand(false);
      setCompacting(false);
      setTurnStats(null);
      setHistoryHint(null);
      setPersistenceWarning(null);
      setInitialHistory(sessionId ? 'metadata' : 'ready');
      // sync 模式：本端切到另一个会话时，请后端打开它。本窗口显示的正是 TUI 当前
      // 会话、且没有别的窗口也在同步时，TUI 一起切过去；否则在旁边另起运行时，
      // TUI 和别的窗口都不动。
      // 不会回环：远端 session_switched 事件的 handler 会先把 activeIdRef 设为该 id，
      // 故由广播回流引起的 sessionId 变化进不来这个分支（条件已不成立），不会再次广播。
      if (sync && sessionId) {
        const observedBeforeSwitch = liveSessionObservationRef.current;
        const epoch = syncEpoch.current;
        const ready = postLiveSwitchSession(sessionId, terminalFollow().leads() ? 'when_free' : undefined)
          .then((result) => {
            if (sessionGenerationRef.current !== switchGeneration) return false;
            // Detached meanwhile, or the stream announced the move before this reply.
            if (epoch !== syncEpoch.current) return !syncRef.current || liveSessionIdRef.current === sessionId;
            // Another atomcode held it, so the runtime opened a copy: follow it
            // there and say so — the original is untouched where it is open.
            if (result.ok && result.forkedFrom && result.sessionId) {
              noticeAfterSwitchRef.current = { sessionId: result.sessionId, text: t('sync.sessionForked') };
              setSessionSwitchNotice(noticeAfterSwitchRef.current.text);
              onSessionId(result.sessionId);
              return false;
            }
            if (result.ok) {
              // The stream open here announces the switch only if its own
              // session's runtime moved. Otherwise it stays with the session
              // left behind, and nothing said here would ever show (#1905).
              const streaming = liveSessionIdRef.current;
              if (streaming !== sessionId && (!result.movedFrom || result.movedFrom !== streaming)) {
                setLiveQueue([]);
                startLiveStream();
              } else if (streaming === sessionId && liveGapRef.current) {
                // Back on the session the open stream shows (a refused switch,
                // or a click straight back). A new snapshot, with the running
                // turn replayed after it, brings what was not drawn meanwhile.
                startLiveStream();
              }
              return true;
            }
            if (result.activeTurn && liveSessionObservationRef.current > observedBeforeSwitch
                && liveSessionIdRef.current === sessionId) {
              // The runtime already acknowledged this destination over SSE.
              // A delayed Busy reply cannot roll that authoritative handover back.
              setSessionSwitchNotice(null);
              setSwitchRetryTarget(null);
              return true;
            }
            if (result.activeTurn && prevId) {
              setSwitchRetryTarget(sessionId);
              noticeAfterSwitchRef.current = { sessionId: prevId, text: t('browse.switchBusy') };
              setSessionSwitchNotice(noticeAfterSwitchRef.current.text);
              onSessionId(prevId);
              return false;
            }
            // The runtime answered and said no (the session is held by another
            // atomcode, say): it is still there and still shared, so go back to
            // the session it has and say why — rather than leave sync and send
            // the next message, over /chat, to the very session that just
            // refused, where it failed again with a line that named nothing.
            if (prevId) {
              const why = result.error ?? 'live runtime rejected the session switch';
              noticeAfterSwitchRef.current = { sessionId: prevId, text: sessionHeldElsewhere(why)
                ? t('sync.sessionInUse')
                : t('sync.switchFailed', { error: why }) };
              setSessionSwitchNotice(noticeAfterSwitchRef.current.text);
              onSessionId(prevId);
              return false;
            }
            throw new Error(result.error ?? 'live runtime rejected the session switch');
          })
          .catch((error) => {
            if (sessionGenerationRef.current !== switchGeneration) return false;
            // Detached meanwhile, or the stream announced the move before this reply.
            if (epoch !== syncEpoch.current) return !syncRef.current || liveSessionIdRef.current === sessionId;
            if (relayUnavailable(error)) {
              // The switch may have succeeded before its reply was lost.
              // Reconcile via the target's live snapshot, never repeat the POST.
              setSessionSwitchNotice(null);
              setRelayWaiting(true);
              return new Promise<boolean>(resolve => {
                relaySwitchRef.current = { id: sessionId, resolve };
                startLiveStream();
              });
            }
            stopLiveStream();
            setCompacting(false);
            setSync(false);
            setBusy(false);
            setQueued([]);
            const why = t('sync.switchFailed', { error: error instanceof Error ? error.message : String(error) });
            setSessionSwitchNotice(why);
            reportFailure(why);
            // The page stays on this session, on its own: its history still
            // loads and the check for a running turn still ends, or the
            // composer would wait for it forever.
            return true;
          });
        switchReadyRef.current = { id: sessionId, generation: switchGeneration, ready };
      }
    }

    if (!sessionId) {
      requestIdRef.current = null;
      return;
    }
    // 已为该会话加载过历史（或它是本 Chat 自建会话）→ 不重复加载、不覆盖。
    if (loadedForRef.current === sessionId) return;

    const projectHash = activeSession?.project_hash;
    if (!projectHash || (activeSession && activeSession.id !== sessionId)) {
      setInitialHistory('metadata');
      return;
    }

    // 标记已为该会话发起加载，避免并发/重复。
    loadedForRef.current = sessionId;
    const loadId = sessionId;
    const loadGeneration = sessionGenerationRef.current;
    const loadRecoveryRevision = chatRecoveryRevision.current;
    const pendingSwitch = switchReadyRef.current;
    const accepted = pendingSwitch?.id === loadId && pendingSwitch.generation === loadGeneration
      ? pendingSwitch.ready : undefined;
    // Live snapshots replace history and abort its fetch. Detached-operation
    // discovery must survive that replacement or the composer stays checking.
    void loadAfterSessionSwitch(accepted,
      () => activeIdRef.current === loadId && sessionGenerationRef.current === loadGeneration,
      () => Promise.allSettled([getActiveChatSessions()]))
      .then(results => {
        // A Stop can resolve while the initial registry check is still in flight.
        if (!results || activeIdRef.current !== loadId || sessionGenerationRef.current !== loadGeneration
          || chatRecoveryRevision.current !== loadRecoveryRevision) return;
        const [activeResult] = results;
        let nextHint: string | null = null;
        if (activeResult.status === 'fulfilled') {
          const active = activeResult.value.includes(loadId);
          transitionChatRecovery({ type: 'active_check_succeeded', active });
          if (active) {
            requestIdRef.current = loadId;
            if (!syncRef.current) setBusy(false);
            setQueued([]);
            nextHint = t('chat.detachedActive');
            pushCommandNotice(t('chat.detachedActive'));
          } else if (requestIdRef.current === loadId) {
            requestIdRef.current = null;
          }
        } else {
          // `/chat` has no stream reattach endpoint. The registry is authoritative
          // when available; if discovery fails, keep the canonical stop alias and
          // fail closed instead of allowing a possibly concurrent send.
          requestIdRef.current = loadId;
          transitionChatRecovery({ type: 'active_check_failed' });
          if (!syncRef.current) setBusy(false);
          setQueued([]);
          // Retry only discovery, without reloading the conversation.
        }

        if (nextHint) setHistoryHint(nextHint);
      });
    void readInitialHistory(projectHash, loadId, accepted);
    // A fork may resolve its metadata later within the same project bucket.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId, activeSession?.id, activeSession?.project_hash]);

  // Retry only the display read. The switch and operation discovery have their
  // own lifecycles and must not be repeated by a history button.
  async function readInitialHistory(projectHash: string, id: string, accepted?: Promise<boolean>) {
    const generation = sessionGenerationRef.current;
    const controller = new AbortController();
    historyAbortRef.current?.abort();
    historyAbortRef.current = controller;
    const current = () => !controller.signal.aborted && activeIdRef.current === id
      && sessionGenerationRef.current === generation;
    const cached = messageCacheRef.current.get(id);
    // A cached conversation keeps its canvas while the refresh runs; only a
    // cold read may cover it with the loading skeleton.
    setInitialHistory(cached?.length ? 'ready' : 'loading');
    const result = await loadAfterSessionSwitch(accepted, current,
      () => readHistoryPage(() => getSessionPage(projectHash, id, controller.signal), Boolean(cached?.length)));
    if (!current() || !result) return;
    setInitialHistory(result.state);
    if (result.state !== 'ready') {
      if (loadedForRef.current === id) loadedForRef.current = null;
      return;
    }
    const { detail } = result;
    loadedForRef.current = id;
    setServerHistory({ session: id, cursor: detail.history_older, baseline: detail.history_older });
    updateSummaryCount(detail.summary_count);
    const cachedTodos = todoCacheRef.current.get(id);
    const cachedVisibility = todoVisibilityCacheRef.current.get(id);
    const tail = historyTailRef.current;
    const tailFrom = tail ? messagesRef.current.findIndex(message => message.turnAnchorId === tail) : -1;
    if (tail && tailFrom >= 0) {
      historyTailRef.current = null;
      // The turn under way has a newer plan than the read, once it touched it.
      const plansHere = messagesRef.current.slice(tailFrom).some(message =>
        message.parts.some(part => part.kind === 'tool' && isTodoTool(part.tool.name)));
      const above = restoreSessionMessages(detail, !plansHere);
      setMessages(current => historyAboveTurn(above, current, tail));
      messageCacheRef.current.delete(id);
      messageCacheCountRef.current.delete(id);
      return;
    }
    const loaded = restoreSessionMessages(detail);
    // A shorter, unpaged backend transcript can lag behind a running turn.
    // Keep the local messages and the matching Todo projection together.
    if (cached?.length && !detail.history_seed && !detail.history_older
        && loaded.length < (messageCacheCountRef.current.get(id) ?? cached.length)) {
      restoreTodoTitles(cached);
      if (cachedTodos) replaceTodoItems(cachedTodos);
      if (cachedVisibility !== undefined) setTodoPanelVisible(cachedVisibility);
    } else if (loaded.length || cached?.length) {
      if (!cached?.length) atBottomRef.current = true;
      replies.discard();
      setMessages(loaded);
      messageCacheRef.current.delete(id);
      messageCacheCountRef.current.delete(id);
    }
  }

  // Only retry a failed discovery read. Lost submissions and failed stops
  // have different semantics and still require explicit reconciliation.
  const retryDiscovery = useRef<(() => void) | null>(null);
  useEffect(() => {
    if (!sessionId || chatRecovery !== 'discovery_failed') return;
    const revision = chatRecoveryRevision.current;
    const generation = sessionGenerationRef.current;
    const controller = new AbortController();
    const current = () => !controller.signal.aborted && activeIdRef.current === sessionId
      && sessionGenerationRef.current === generation && chatRecoveryRevision.current === revision;
    let pending = false;
    let delay = 2000;
    let timer: number;
    const check = async () => {
      if (pending || !current()) return;
      clearTimeout(timer);
      pending = true;
      try {
        const active = (await getActiveChatSessions(controller.signal)).includes(sessionId);
        if (!current()) return;
        if (!active && requestIdRef.current === sessionId) requestIdRef.current = null;
        transitionChatRecovery({ type: 'active_check_succeeded', active });
      } catch {
        if (!current()) return;
        delay = Math.min(15000, delay * 2);
        timer = window.setTimeout(check, delay);
      } finally {
        pending = false;
      }
    };
    retryDiscovery.current = check;
    timer = window.setTimeout(check, delay);
    window.addEventListener('online', check);
    return () => {
      clearTimeout(timer);
      controller.abort();
      window.removeEventListener('online', check);
      retryDiscovery.current = null;
    };
  }, [sessionId, chatRecovery]);

  // How close to the bottom (px) still counts as "at the bottom" — a small slack so
  // sub-pixel rounding / layout jitter during streaming doesn't wrongly release follow.
  const BOTTOM_SLACK = 2;
  const recomputeAtBottom = () => {
    const el = scrollRef.current;
    if (!el || document.visibilityState === 'hidden') return;
    const navigationFollow = navScrollIntent.current.onScroll(el);
    if (navigationFollow !== null) {
      atBottomRef.current = navigationFollow;
      setShowJumpBtn(!navigationFollow);
      return;
    }
    // An earlier page keeps what was being read in place, which can be the very
    // end of it. Nobody went back down: that took the page away again.
    const placed = timelinePlacedRef.current !== null && Math.abs(el.scrollTop - timelinePlacedRef.current) < 1;
    const atBottom = placed || (timelineStart !== null && range.end < messages.length)
      || (historyDisplay.active && !historyDisplay.showLive) ? false : scrollRestorationRef.current
      ? scrollRestorationRef.current.onScroll()
      : (el.clientHeight > 0 ? el.scrollHeight - el.scrollTop - el.clientHeight <= BOTTOM_SLACK : null);
    if (atBottom === null) return;
    if (!atBottom && timelineStart === null) setTimelineStart(timeline.windowStart);
    if (atBottom && timelineStart !== null && range.end >= messages.length) setTimelineStart(null);
    atBottomRef.current = atBottom;
    setShowJumpBtn(!atBottom && moreBelow.current());
  };
  // A conversation opens at its latest message, wherever the one before it was
  // being read. Emptying the view tells nobody: one left at its very top does not
  // scroll, so its arrow stayed over the loading page and the next conversation
  // opened at its beginning.
  const openAtLatest = () => {
    timelinePlacedRef.current = null;
    scrollRestorationRef.current?.interact();
    atBottomRef.current = true;
    setShowJumpBtn(false);
  };
  const scrollToBottom = (behavior: ScrollBehavior = 'auto') => {
    timelineIgnoreScrollRef.current = performance.now() + 800; timelineAnchorRef.current = null; timelinePlacedRef.current = null;
    setTimelineStart(null);
    navScrollIntent.current.interact();
    setHistoryTarget(null); setHistoryReset(value => value + 1);
    setHistoryDisplay({ active: false, showLive: true, liveStart: 0 });
    if (behavior === 'smooth') navScrollIntent.current.followBottom();
    scrollRestorationRef.current?.interact();
    atBottomRef.current = true;
    setShowJumpBtn(false);
    const el = scrollRef.current;
    const generation = sessionGenerationRef.current;
    if (el) requestAnimationFrame(() => {
      if (generation === sessionGenerationRef.current && scrollRef.current === el && el.isConnected) {
        el.scrollTo({ top: el.scrollHeight, behavior });
      }
    });
  };

  // Follow streaming output ONLY while the user is at the bottom. Scrolling up
  // releases the follow (recomputeAtBottom on the container's scroll event sets
  // atBottomRef=false), so history stays put mid-stream. Instant behavior so the
  // programmatic scroll lands immediately and the next scroll event reads "at bottom".
  useEffect(() => {
    if (document.visibilityState !== 'hidden') scrollRestorationRef.current?.layout();
  }, [messages, tokens, queued.length]);

  useEffect(() => {
    const restore = createScrollRestoration({
      viewport: () => scrollRef.current,
      followingTop: bottom => {
        const viewport = scrollRef.current;
        if (!viewport || positionedTurnRef.current === turnAnchorRef.current) return bottom;
        const anchor = Array.from(viewport.querySelectorAll<HTMLElement>('[data-turn-anchor]'))
          .find(node => node.dataset.turnAnchor === turnAnchorRef.current);
        if (!anchor) return bottom;
        positionedTurnRef.current = turnAnchorRef.current;
        const top = viewport.scrollTop + anchor.getBoundingClientRect().top - viewport.getBoundingClientRect().top
          - parseFloat(getComputedStyle(viewport).paddingTop);
        if (bottom > top + 2) {
          // A long prompt opens at its beginning even when it fills the viewport.
          atBottomRef.current = false;
          setShowJumpBtn(true);
          return Math.max(0, top);
        }
        return bottom;
      },
      session: () => activeIdRef.current,
      following: () => atBottomRef.current,
      setFollowing: (following) => {
        atBottomRef.current = following;
        setShowJumpBtn(!following);
      },
      schedule: (run) => requestAnimationFrame(run),
      cancel: (id) => cancelAnimationFrame(id),
    });
    scrollRestorationRef.current = restore;
    const visibility = () => {
      if (document.hidden) {
        recapWait.current.left();
        restore.suspend();
      } else {
        recapWait.current.back();
        restore.resume();
      }
    };
    const pagehide = () => restore.suspend();
    const pageshow = () => restore.resume();
    const layout = () => { if (document.visibilityState !== 'hidden') restore.layout(); };
    document.addEventListener('visibilitychange', visibility);
    window.addEventListener('pagehide', pagehide);
    window.addEventListener('pageshow', pageshow);
    window.addEventListener('resize', layout);
    window.visualViewport?.addEventListener('resize', layout);
    restore.layout();
    return () => {
      restore.dispose();
      recapWait.current.back();
      scrollRestorationRef.current = null;
      document.removeEventListener('visibilitychange', visibility);
      window.removeEventListener('pagehide', pagehide);
      window.removeEventListener('pageshow', pageshow);
      window.removeEventListener('resize', layout);
      window.visualViewport?.removeEventListener('resize', layout);
    };
  }, []);

  useEffect(() => {
    const release = () => { timelineScrollbarDragRef.current = false; };
    window.addEventListener('pointerup', release);
    window.addEventListener('pointercancel', release);
    window.addEventListener('blur', release);
    return () => {
      window.removeEventListener('pointerup', release);
      window.removeEventListener('pointercancel', release);
      window.removeEventListener('blur', release);
    };
  }, []);

  // Track both viewport height (keyboard/composer) and delayed content layout.
  // The observer reconnects as landing/chat branches mount different elements.
  useEffect(() => {
    const el = scrollRef.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => {
      if (document.visibilityState !== 'hidden') scrollRestorationRef.current?.layout();
    });
    observer.observe(el);
    const content = el.querySelector('.timeline-inner');
    if (content) observer.observe(content);
    scrollRestorationRef.current?.layout();
    return () => observer.disconnect();
  }, [messages.length === 0, restoring, sessionId]);


  // Abort the live (/live) stream + cancel any pending reconnect timer if the
  // component unmounts while sync is on.
  useEffect(() => () => {
    syncEpoch.current++;
    replies.discard();
    requestIdRef.current = null;
    finishRelaySwitch();
    liveAbortRef.current?.abort();
    if (reconnectTimerRef.current !== null) clearTimeout(reconnectTimerRef.current);
  }, []);

  // A real navigation increments the generation, including A -> B -> A.
  // /chat assigning an id to our first turn keeps the same generation and mode.
  const modeGeneration = sessionGenerationRef.current;
  const syncSession = sync ? sessionId : null;
  useLayoutEffect(() => {
    prePlanModel.current = null;
    setChatTurnMode(null);
    if (!sync) liveMode.current = null;
    const observed = liveMode.current;
    const initial = initModeState(observed?.generation === modeGeneration ? observed.mode : 'build');
    setModeState(initial);
    if ((!sync || syncSession) && observed?.generation !== modeGeneration) {
      void modeRequests.load(() => getApprovalMode(sessionId, !sync), mode => {
        if (sessionGenerationRef.current !== modeGeneration || syncRef.current !== sync) return;
        setModeState(state => state === initial ? initModeState(mode) : state);
      }).catch(() => {}); // Retain Build until a selection or an authoritative snapshot.
    }
    return () => modeRequests.invalidate();
  }, [modeGeneration, sync, syncSession]);

  // 斜杠菜单：点击外部关闭
  useEffect(() => {
    if (!slashOpen) return;
    const h = (e: MouseEvent) => {
      if (slashRef.current && !slashRef.current.contains(e.target as Node)) {
        setSlashOpen(false);
      }
    };
    document.addEventListener('mousedown', h);
    return () => document.removeEventListener('mousedown', h);
  }, [slashOpen]);

  // @ 菜单：点击外部关闭
  useEffect(() => {
    if (!atOpen) return;
    const h = (e: MouseEvent) => {
      if (atRef.current && !atRef.current.contains(e.target as Node)) {
        setAtOpen(false);
      }
    };
    document.addEventListener('mousedown', h);
    return () => document.removeEventListener('mousedown', h);
  }, [atOpen]);

  const atSessionKey = JSON.stringify([atQuery, cwd, sessionId, activeSession?.project_hash]);
  useEffect(() => {
    if (!atOpen || atKind === 'files') { setAtSessionsFor(null); return; }
    let cancelled = false;
    const controller = new AbortController();
    setAtSessionsFor(null);
    setAtSessionError(false);
    setAtSessions([]);
    const timer = window.setTimeout(() => {
      sessionReferenceCandidates(atQuery, cwd, controller.signal).then(sessions => {
        if (!cancelled) setAtSessions(rankSessionReferences(sessions, cwd, sessionId, activeSession?.project_hash));
      }).catch(() => { if (!cancelled) setAtSessionError(true); })
        .finally(() => { if (!cancelled) setAtSessionsFor(atSessionKey); });
    }, 150);
    return () => { cancelled = true; controller.abort(); window.clearTimeout(timer); };
  }, [atOpen, atKind, atQuery, cwd, sessionId, activeSession?.project_hash]);

  // @ 文件菜单：把 @ 后文本拆成「目录段 + 过滤词」，以支持进入子目录 / 返回上级。
  // 例如 "examples/fo" → 列 cwd/examples 的内容，并按前缀 "fo" 过滤。
  const { scopeDir: atDirPart, filter: atFilter } = splitAtToken(atQuery);
  const atTargetDir =
    atDirPart === ''
      ? cwd
      : atDirPart.startsWith('/') || atDirPart.startsWith('~')
        ? atDirPart
        : cwd.replace(/\/+$/, '') + '/' + atDirPart;

  // 目录变化（cwd 切换 / 进入子目录）时重新拉取；仅过滤词变化不触发。后端会 canonicalize `..`。
  // 有过滤词时是搜索模式（下方 effect 负责），这里跳过，省掉一次用不到的 /fs/list 请求。
  useEffect(() => {
    if (!atOpen || atFilter !== '') return;
    let cancelled = false;
    setAtLoading(true);
    listDir(atTargetDir)
      .then((r) => {
        if (cancelled) return;
        const items: { name: string; is_dir: boolean }[] = [];
        for (const d of r.dirs) items.push({ name: d, is_dir: true });
        if (r.files) for (const f of r.files) items.push({ name: f, is_dir: false });
        items.sort((a, b) => a.name.localeCompare(b.name));
        setAtItems(items);
      })
      .catch(() => { if (!cancelled) setAtItems([]); })
      .finally(() => { if (!cancelled) setAtLoading(false); });
    return () => { cancelled = true; };
  }, [atOpen, atTargetDir]);

  // 有过滤词时改走 /fs/search：递归、gitignore 感知、跨层子串匹配（对齐 CLI 的 @ 弹窗），
  // 而不是只在单层目录里前缀匹配。debounce 150ms + AbortController 取消在途请求，避免每次
  // 按键都递归走一遍大仓。无过滤词（或以 / 结尾下钻）仍用上面的 listDir 逐级浏览。
  //
  // 搜索根用 atTargetDir（= cwd + 作用域段，且支持绝对/`~` 路径，与下钻一致），只把过滤词
  // 发给后端；返回的路径相对该根，故补回作用域前缀 atDirPart 才是完整可插入的相对/绝对路径。
  // 这样 `@/etc/host`、`@~/proj/foo` 这类绝对作用域也能搜（否则固定根在 cwd 会永远搜不到）。
  useEffect(() => {
    if (!atOpen || atFilter === '') return;
    let aborted = false;
    const controller = new AbortController();
    const scopePrefix = atDirPart; // 该次搜索所属的作用域，落定于发起时刻
    const forQuery = atQuery;      // 结果归属的 token；到货时记为已就绪
    const timer = window.setTimeout(() => {
      searchFiles(atTargetDir, atFilter, controller.signal)
        .then((r) => {
          if (aborted) return;
          setAtSearchItems(
            (r.matches || []).map((m) => ({ path: scopePrefix + m.path, is_dir: m.is_dir })),
          );
          setAtSearchFor(forQuery);
        })
        .catch(() => { if (!aborted) { setAtSearchItems([]); setAtSearchFor(forQuery); } });
    }, 150);
    return () => { aborted = true; controller.abort(); window.clearTimeout(timer); };
  }, [atOpen, atTargetDir, atFilter]);

  // 菜单可见行。两种模式：
  //  · 搜索模式（有过滤词）：展示 /fs/search 的跨层结果，`path` 已是补好作用域前缀的完整
  //    相对/绝对路径，`full` 让 chooseAtRow 直接整体插入（不再拼 atDirPart）。
  //  · 下钻模式（无过滤词）：进入子目录后首行「..」返回上级；其余是该层内容。
  const searchMode = atFilter !== '';
  const atRows: { name: string; is_dir: boolean; up?: boolean; full?: string; session?: SessionMetaWithProject }[] = [];
  if (searchMode) {
    for (const m of atSearchItems) atRows.push({ name: m.path, is_dir: m.is_dir, full: m.path });
  } else {
    if (atDirPart) atRows.push({ name: '..', is_dir: true, up: true });
    for (const it of atItems) atRows.push(it);
  }
  if (atKind === 'sessions') atRows.length = 0;
  if (atKind !== 'files') for (const session of atSessions) {
    atRows.push({ name: session.name, is_dir: false, session });
  }
  // 搜索结果尚未对上当前 token（首次进入 / 键入中，debounce+请求在途）即视为加载中，避免
  // 闪现上一次 query 的旧结果或过早的 "No files found"。下钻模式沿用 listDir 的 atLoading。
  const atMenuLoading = (atKind !== 'files' && atSessionsFor !== atSessionKey)
    || (atKind !== 'sessions' && (searchMode ? atSearchFor !== atQuery : atLoading));

  useEffect(() => {
    if (!atOpen) return;
    requestAnimationFrame(() => {
      const container = atRef.current;
      const active = container?.querySelector<HTMLButtonElement>('.at-row.active');
      if (container && active) ensureActiveDescendantVisible(container, active);
    });
  }, [atIndex, atOpen, atRows.length]);

  // ── 共享的实时流启/停逻辑 ──
  function startLiveStream() {
    // Abort any prior stream FIRST. /live is a broadcast channel, so a leaked
    // subscription would re-deliver every turn event (duplicate tool rows, double
    // token counts). startLiveStream is reachable from mount, toggleSync, and
    // session_switched — without this, those overlap into N concurrent streams.
    replies.flush();
    liveGapRef.current = false;
    liveAbortRef.current?.abort();
    if (reconnectTimerRef.current !== null) {
      clearTimeout(reconnectTimerRef.current);
      reconnectTimerRef.current = null;
    }
    const controller = new AbortController();
    liveAbortRef.current = controller;
    lastLiveActivityRef.current = Date.now();

    // /live can silently die after a long idle (proxy / OS TCP timeout), and
    // the daemon stays alive — so a prompt sent afterwards reaches the daemon
    // (the synced TUI shows it) but its `user` echo never arrives here and the
    // message is missing in the webui. On stream death we RECONNECT instead of
    // dropping sync: the fresh snapshot re-renders the whole conversation,
    // recovering anything sent while the stream was down, and resumes live
    // events. Backoff caps the retry rate; after a run of failures (daemon
    // genuinely gone) we fall back to non-sync so the user isn't stuck.
    let attempt = 0;
    let offlineAttempts = 0;
    const scheduleReconnect = (startedAt: number, error?: unknown) => {
      // Superseded by a newer stream (session switch / manual toggle / watchdog)
      // — that one owns reconnection now.
      if (controller.signal.aborted) return;
      replies.flush();
      // A connection that stayed up a while was healthy → reset the backoff so a
      // later idle-death starts fresh. A connect that dies immediately keeps
      // escalating, so a broken/flapping daemon backs off and eventually falls
      // to non-sync instead of hammering ~1s reconnects (each re-snapshots the
      // whole conversation). NB: do NOT reset on every byte — the snapshot's
      // first byte would pin backoff at 1s forever.
      if (Date.now() - startedAt >= 30000) attempt = 0;
      // Waiting for a sleeping host must not exhaust the ordinary failure
      // budget. Only reconnect the read-only subscription, never a submission.
      const offline = relayUnavailable(error);
      if (offline) {
        setRelaySessionMissing(error instanceof ApiCallError && error.status === 404);
        setRelayWaiting(true);
        attempt = 0;
        offlineAttempts = Math.min(offlineAttempts + 1, 5);
      } else {
        attempt += 1;
        offlineAttempts = 0;
      }
      if (error instanceof SseEventTooLargeError || attempt > 6) {
        const message = t('sync.reconnectFailed');
        pushReplyNotice(error instanceof SseEventTooLargeError ? message + ' ' + error.message : message, 'error');
        stopLiveStream();
        liveLifecycleRef.current = createLiveLifecycleState();
        restorePendingSteers();
        setSync(false);
        setCompacting(false);
        setBusy(false);
        returnQueued();
        setLiveApprovals([]);
        setUserInputReq(null);
        setHistoryHint(message);
        return;
      }
      const delay = Math.min(1000 * 2 ** ((offline ? offlineAttempts : attempt) - 1), 15000);
      reconnectTimerRef.current = window.setTimeout(() => {
        reconnectTimerRef.current = null;
        if (!controller.signal.aborted) run();
      }, delay);
    };
    const run = () => {
      const startedAt = Date.now();
      streamLive(
        (event) => {
          // Abort alone does not retract a callback already queued by the old
          // reader. Controller identity is the live-stream generation fence.
          if (liveAbortRef.current === controller && !controller.signal.aborted) {
            if (event.type === 'snapshot') {
              finishRelaySwitch(event.session_id);
              offlineAttempts = 0;
              setRelaySessionMissing(false);
              setRelayWaiting(false);
            }
            onLiveEvent(event);
          }
        },
        controller.signal,
        activeIdRef.current,
        () => {
          // Heartbeat for the staleness watchdog (any byte incl. keepalive ping).
          if (liveAbortRef.current === controller && !controller.signal.aborted) lastLiveActivityRef.current = Date.now();
        },
      )
        .then(() => scheduleReconnect(startedAt)) // clean server close → reconnect
        .catch(error => scheduleReconnect(startedAt, error)); // error → reconnect
    };
    run();
  }

  function stopLiveStream(detaching = false) {
    replies.finish();
    syncEpoch.current++;
    // Manual detach still needs the standalone history and active-chat checks.
    finishRelaySwitch(detaching ? activeIdRef.current ?? undefined : undefined);
    setRelaySessionMissing(false);
    setRelayWaiting(false);
    liveAbortRef.current?.abort();
    liveAbortRef.current = null;
    if (reconnectTimerRef.current !== null) {
      clearTimeout(reconnectTimerRef.current);
      reconnectTimerRef.current = null;
    }
  }

  // A URL with a session is resolved asynchronously. Its switch above opens
  // the scoped stream. An unscoped snapshot racing that lookup would replace
  // the requested conversation with the terminal's current one on reload.
  useEffect(() => {
    if (sync && !restoring && !activeIdRef.current && !liveAbortRef.current) {
      startLiveStream();
    }
    // Later sync changes are owned by toggleSync.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [restoring]);

  // 实时流保活看门狗：daemon 每 15s 发一次 keepalive ping，健康连接至少每
  // 15s 有字节。若 45s（约 3 个 ping）无任何字节，说明连接已「静默半开」
  // （长时间空闲后被代理/OS 掐断却没有 FIN，reader.read() 会一直挂着，既不
  // 报错也收不到消息 —— 正是「隔很久后发消息 webui 不显示、TUI 却有」的成因）。
  // 此时主动重连：abort 会解开挂起的 read，新连接的 snapshot 重绘整段对话，
  // 找回期间漏收的消息并恢复实时事件。
  useEffect(() => {
    if (!sync) return;
    const id = setInterval(() => {
      if (liveAbortRef.current && reconnectTimerRef.current === null && Date.now() - lastLiveActivityRef.current > 45000) {
        // startLiveStream 会先 abort 旧流再重连（内部已处理重入）。
        startLiveStream();
      }
    }, 15000);
    const resume = () => {
      if (!hasRelayPairing() || !liveAbortRef.current) return;
      if (reconnectTimerRef.current !== null || Date.now() - lastLiveActivityRef.current > 45000) {
        startLiveStream();
      }
    };
    const visible = () => { if (document.visibilityState === 'visible') resume(); };
    window.addEventListener('online', resume);
    document.addEventListener('visibilitychange', visible);
    return () => {
      clearInterval(id);
      window.removeEventListener('online', resume);
      document.removeEventListener('visibilitychange', visible);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sync]);

  // 把 sync 状态写回 URL 的 ?sync 参数，使刷新后能保持当前开/关状态
  // （否则关掉同步后 URL 仍带 sync=1，刷新一下又被重新开启 —— issue #816）。
  // 覆盖所有改变 sync 的入口：toggleSync、以及实时流出错时的自动关闭。
  // 用 replaceState 避免在浏览器历史里堆积条目。
  useEffect(() => {
    try {
      const url = new URL(location.href);
      if (sync) url.searchParams.set('sync', '1');
      else url.searchParams.delete('sync');
      history.replaceState(history.state, '', url.toString());
    } catch { /* URL/history 不可用时忽略 */ }
  }, [sync]);

  // ── Shared history → display conversion (reused by session load AND live snapshot) ──
  function sessionMessagesToDisplay(msgs: SessionMessage[], projectState = true, todoState?: TodoItem[]): Message[] {
    const loaded: Message[] = [];
    const todoTitles: TodoTitles = new Map();
    const pendingTodoCalls = new Map<string, { name: string; args: string }>();
    const displayTools = new Map<string, ToolRow>();
    const orderedTodoCalls: TodoProjectionCall[] = [];
    const todoCallEpochs = new Map<string, number>();
    let inputEpoch = 0;
    for (const msg of msgs) {
      if (msg.role === 'user') {
        if (isUserInterruptionMessage(msg)) {
          const previous = [...loaded].reverse().find(message => message.role === 'assistant');
          if (previous) previous.turnStop = 'cancelled';
          continue;
        }
        if (isInternalHistoryUserMessage(msg.content ?? '', msg.synthetic)) continue;
        inputEpoch += 1;
        const displayUser = displayHistoryUser(msg.content ?? '', msg.images);
        loaded.push({
          role: 'user',
          sourceSeq: msg.source_seq,
          turnId: msg.turn_id,
          specPinned: msg.task_spec_pinned,
          parts: [{ kind: 'text', text: displayUser.text }],
          images: displayUser.images,
          ts: msg.created_at,
          retainedHistory: isRetainedHistoryUserMessage(msg),
        });
      } else if (msg.role === 'assistant') {
        if (isInternalHistoryAssistantMessage(msg)) continue;
        // Text comes first (the LLM speaks, then calls tools), so the part
        // order for a persisted round is [text, tool, tool, …].
        const parts: MsgPart[] = [];
        if (msg.content) parts.push({ kind: 'text', text: msg.content });
        for (const tc of msg.tool_calls ?? []) {
          const tool = historyToolRow(tc);
          const { args } = tool;
          tool.detail = formatToolDetail(tc.name, args, todoTitles);
          parts.push({ kind: 'tool', tool });
          displayTools.set(tc.id, tool);
          pendingTodoCalls.set(tc.id, { name: tc.name, args });
          if (isTodoTool(tc.name)) {
            orderedTodoCalls.push({ id: tc.id, name: tc.name, args });
            todoCallEpochs.set(tc.id, inputEpoch);
          }
        }
        loaded.push({ role: 'assistant', parts, ts: msg.created_at });
      } else if (msg.role === 'tool' && msg.tool_result) {
        const result = msg.tool_result;
        const tool = displayTools.get(result.call_id);
        if (tool) {
          Object.assign(tool, historyToolPatch(result, msg.content));
          tool.webSource = webSourceUpdate(tool.name, tool.args, msg.content ?? '', result.success);
          const pending = pendingTodoCalls.get(result.call_id);
          if (pending && isTodoTool(pending.name)) {
            const call = orderedTodoCalls.find(candidate => candidate.id === result.call_id);
            if (call) call.success = result.success;
            const projected = projectTodoCalls([], orderedTodoCalls);
            todoTitles.clear();
            projected.committed.forEach((item, index) => todoTitles.set(index + 1, item.content));
          }
          pendingTodoCalls.delete(result.call_id);
        }
      }
      // system messages: skip
    }
    if (!projectState) return loaded;
    // The server supplies committed state, including plans lost to compaction.
    // Pending work after that boundary arrives through the live tool events.
    const restoredProjection = restoreTodoProjection(orderedTodoCalls, todoState);
    const restoredTodoItems = restoredProjection.committed;
    const priorTodoCalls = orderedTodoCalls.filter(
      (call) => (todoCallEpochs.get(call.id) ?? 0) < inputEpoch,
    );
    const currentTodoCalls = orderedTodoCalls.filter(
      (call) => todoCallEpochs.get(call.id) === inputEpoch,
    );
    const priorTodoItems = projectTodoCalls([], priorTodoCalls).committed;
    const restoredTodoVisible = restoredTodoItems.some((item) => item.status !== 'completed')
      || projectTodoCalls(todoState ?? priorTodoItems, currentTodoCalls).hasApplicable;
    pendingTodoCallsRef.current = todoState === undefined ? pendingTodoCalls : new Map();
    todoBatchRef.current = restoredProjection.hasUnresolved
      ? { base: [], calls: orderedTodoCalls, visibleBase: false }
      : { base: restoredTodoItems, calls: [], visibleBase: restoredTodoVisible };
    setTodoPreview(restoredProjection.hasUnresolved ? restoredProjection.preview : null);
    replaceTodoItems(restoredTodoItems);
    setTodoPanelVisible(
      restoredTodoVisible
        && (restoredProjection.preview.length > 0 || restoredTodoItems.length > 0),
    );
    return loaded;
  }

  function restoreSessionMessages(data: {
    messages: SessionMessage[];
    history_seed?: SessionMessage[];
    todo_state?: TodoItem[];
  }, projectState = true): Message[] {
    const loaded = sessionMessagesToDisplay(data.messages, projectState && !data.history_seed, data.todo_state);
    if (projectState && data.history_seed) sessionMessagesToDisplay(data.history_seed, true, data.todo_state);
    return loaded;
  }

  // ── Live SSE adapter: map LiveWireEvent → SSEEvent (for variants that overlap) ──
  function liveToSSE(e: LiveWireEvent): SSEEvent | null {
    switch (e.type) {
      case 'text': return { type: 'text', content: e.content };
      case 'reasoning': return { type: 'reasoning', content: e.content };
      case 'tool_start': return { type: 'tool_start', id: e.id, name: e.name, arguments: e.arguments };
      case 'tool_output': return { type: 'tool_output', chunk: e.chunk };
      case 'tool_progress': return { type: 'tool_progress', id: e.id, progress: e.progress };
      case 'tool_result': return { type: 'tool_result', id: e.id, name: e.name, output: e.output, success: e.success, duration_ms: e.duration_ms, images: e.images, diff_stats: e.diff_stats };
      case 'context_summary': return e;
      case 'context_compacting': return e;
      case 'tokens': return { type: 'tokens', prompt: e.prompt, completion: e.completion, total: e.total };
      case 'provider_retry': return { type: 'provider_retry', message: e.message };
      case 'warning': return { type: 'warning', message: e.message };
      case 'persistence_warning': return { type: 'persistence_warning', message: e.message };
      case 'rate_limited': return { type: 'rate_limited', reset_at_display: e.reset_at_display, reset_label: e.reset_label, secs_until_reset: e.secs_until_reset, auto_resuming: e.auto_resuming, server_message: e.server_message ?? null };
      // NOTE: no artifact_* mapping. This is safe today because the /sync live
      // wire forwards raw TextDelta with the ``` fences intact (see to_wire in
      // live_api.rs — it does NOT run text through ArtifactDetector), so the
      // Markdown renderer sees code blocks directly. The /chat path strips them
      // into artifact_* events, which handleEvent reconstructs. If the live path
      // ever adopts the ArtifactDetector, add artifact_start/content/end here or
      // /sync will silently drop fenced code again.
      case 'command_output': return { type: 'command_output', text: e.text };
      default: return null;
    }
  }

  // ── Live event handler ──
  function bindNavigationTurn(key: 'pendingSteerId' | 'chatRequestId', inputId: string, turnId: number) {
    setMessages(current => {
      const index = current.findIndex(message => message.role === 'user' && message[key] === inputId);
      if (index < 0 || current[index].turnId === turnId) return current;
      const next = current.slice();
      // Only a message that opened a turn is given its ID.
      next[index] = { ...current[index], turnId, joinsTurn: false };
      return next;
    });
  }

  function onLiveEvent(e: LiveWireEvent) {
    // The live-only cases below bypass handleEvent, including idle, approvals,
    // diagnostics and the next input. A snapshot replaces the entire tail.
    if (e.type === 'snapshot') replies.discard();
    else if (e.type !== 'text') replies.flush();
    if (e.type === 'loop_changed') {
      recapAutonomy.current.loop = e.active;
      setLoopSampledAt(Date.now());
      setLoopProgress(e.active ? e : null);
      return;
    }
    if (e.type === 'goal_changed') {
      recapAutonomy.current.goal = e.active;
      setGoalSampledAt(Date.now());
      setGoalProgress(e);
      // The bar leaves with the goal, so say how it ended. A cancel was asked for here.
      if (goalRef.current?.active && !e.active && e.terminal && e.terminal !== 'cancelled') {
        const text = t(e.terminal === 'met' ? 'goal.met' : 'goal.ended', { reason: e.last_reason || e.condition || '' });
        // After the reply, or after whatever command notice followed it.
        setMessages(prev => {
          const last = prev[prev.length - 1];
          const part = { kind: 'notice' as const, text };
          return last?.role === 'assistant'
            ? [...prev.slice(0, -1), { ...last, parts: [...last.parts, part] }]
            : [...prev, { role: 'system', parts: [part], ts: Date.now() }];
        });
      }
      goalRef.current = e;
      return;
    }
    // snapshot：确立实时会话 id 并把视图切到它（连上即对齐）。
    if (e.type === 'snapshot') {
      recapAutonomy.current = { goal: !!e.goal?.active, loop: !!e.loop_progress?.active };

      // Sidebar selection can precede the runtime handover. Discover again
      // once the live owner confirms which session this stream belongs to.
      notifyChatRuntimeChanged(e.session_id || null);
      promptHistoryRef.current.reset();
      promptHistoryRevision.current++;
      liveSessionObservationRef.current++;
      cancelInitialHistory();
      serverHistoryRequest.current?.abort();
      serverHistoryRequest.current = null;
      setServerHistoryLoading(false);

      setCurrentTurnModel(null);
      currentTurnModelRef.current = null;
      if (activeIdRef.current !== e.session_id) resetSummaryCount();
      updateSummaryCount(e.summary_count);
      setCompacting(false);
      setLiveSnapshotReady(true);
      setGoalSampledAt(Date.now());
      setGoalProgress(e.goal ?? null);
      goalRef.current = e.goal ?? null;
      // The snapshot already holds the round under way, unless it came first.
      if (e.goal && e.messages.length) goalRoundRef.current = goalRoundKey(e.goal);
      setLoopSampledAt(Date.now());
      setLoopProgress(e.loop_progress ?? null);
      liveSessionIdRef.current = e.session_id || null;
      setTerminalView(e.terminal ?? null);
      // Historical timestamps come from the daemon's native transcript projection.
      // Older sessions may not have transcript records; leave those timestamps absent
      // instead of relabelling the whole conversation with the reconnect wall clock.
      const isNewSession = activeIdRef.current !== e.session_id;
      if (e.session_id) {
        if (isNewSession) {
          sessionGenerationRef.current += 1;
          setCompactCommand(false);
        }
        activeIdRef.current = e.session_id;
        loadedForRef.current = e.session_id;
      }
      let loaded = segmentMessages(restoreSessionMessages(e));
      const previousHistory = serverHistoryRef.current;
      const prefix = previousHistory.session === e.session_id
        ? preservedHistoryPrefix(messagesRef.current, loaded, previousHistory.baseline, e.history_older) : [];
      if (prefix.length > 0) {
        loaded = [...prefix, ...loaded];
        setServerHistory({ session: e.session_id, cursor: previousHistory.cursor, baseline: e.history_older });
      } else {
        setServerHistory({ session: e.session_id, cursor: e.history_older, baseline: e.history_older });
        if (e.history_older || previousHistory.baseline) {
          setTimelineStart(null);
          timelineAnchorRef.current = null;
        }
      }
      // A new session starts at the bottom. Reconnection to the same session
      // must preserve whether the reader was following or inspecting history.
      if (e.session_id && isNewSession) openAtLatest();
      // A persisted snapshot does not carry live activity. Replay emits the
      // authoritative input/state observations immediately after it; only those
      // may restore `busy`. In particular, a history ending in a user message can
      // be an already-failed turn and must not manufacture an in-flight reply.
      const queueDisposition = liveSnapshotQueueDisposition(
        liveLifecycleRef.current.running || busyRef.current,
        queuedRef.current.length,
      );
      const lifecycle = reduceLiveLifecycle(liveLifecycleRef.current, { type: 'snapshot' });
      liveLifecycleRef.current = lifecycle.state;
      const restored = restoreLiveSnapshot(loaded);
      for (const pending of pendingSelfEchoRef.current) pending.dropped = true;
      setMessages(restored.messages.length > 0 ? restored.messages : []);
      // A reconnect can replace the transcript even for the same session.
      // Its snapshot cannot confirm that the last turn is still interrupted.
      setCancelledTurn(null);
      setBusy(restored.running);
      if (queueDisposition.discardQueued) {
        returnQueued();
        pushCommandNotice(t('sync.reconnectTerminalUnknown'));
      }
      setLiveApprovals([]);
      setUserInputReq(null);
      setHistoryHint(null);
      // 连上时回显当前生效的模型，让下拉框与 TUI / 其他端保持一致。
      if (e.provider) rememberRuntimeModel({ provider: e.provider, model: e.model });
      if (e.provider && !providerPinnedRef.current) {
        providerRef.current = e.provider;
        confirmedProviderRef.current = e.provider;
        setProvider(e.provider);
      }
      // 同步当前审批模式，让新 tab 显示正确的模式 pill（含别的 tab 切成的 Auto/Plan）。
      if (e.mode) observeLiveMode(e.mode);
      // 把稳定的 session_id 告知 App，接入侧边栏历史 + URL 刷新恢复。
      // 与 /chat 的 'done' 事件同路径：activeIdRef + loadedForRef 标记，
      // 避免 App 回填 project_hash 时触发重复加载覆盖当前画布。
      if (e.session_id) onSessionId(e.session_id);
      return;
    }
    // 模型切换是进程级（全局），与正在查看哪个会话无关。provider 事件是运行时
    // ProviderChanged 的权威回声（本端确认的切换 / 别的 tab / TUI），一律采纳并解除
    // pin——pin 只用于防止「重连快照」回退一次尚未传播的本地切换，不该挡真实的变更事件，
    // 否则本端切过一次模型后就永远不再跟随 TUI 的模型切换（S1）。
    if (e.type === 'provider_selection_pending') {
      currentTurnModelRef.current = e.current;
      setCurrentTurnModel(e.current);
      return;
    }
    if (e.type === 'provider') {
      // A live selection supersedes any relay retry waiting on this tab.
      if (hasRelayPairing()) modelSwitchRequest.current++;
      rememberRuntimeModel({ provider: e.provider, model: e.model });
      providerRef.current = e.provider;
      confirmedProviderRef.current = e.provider;
      setProvider(e.provider);
      providerPinnedRef.current = false;
      return;
    }
    if (e.type === 'model') {
      // Model metadata from the still-running request belongs to its captured
      // provider, never to the selection that will serve the following turn.
      if (currentTurnModelRef.current) {
        const current = {...currentTurnModelRef.current, model:e.model};
        currentTurnModelRef.current = current;
        setCurrentTurnModel(current);
        return;
      }
      const current = runtimeModelRef.current;
      if (current) rememberRuntimeModel({ ...current, model: e.model });
      return;
    }
    if (e.type === 'reasoning_effort') {
      if (providerRef.current === e.provider) {
        setReasoningEffort({ provider: e.provider, effort: e.effort });
        if (e.transition) {
          pushCommandNotice(t(e.transition.next_turn ? 'effort.nextTurn' : 'effort.nextRequest', {
            previous: e.transition.previous ?? t('effort.default'),
            effort: e.effort ?? t('effort.default'),
          }));
        }
      }
      return;
    }
    // The previous stream can still be alive while a sidebar switch is
    // awaiting its receipt. Its mode cannot confirm the new page's choice.
    if (e.type === 'mode') {
      if (syncRef.current && liveSessionIdRef.current === activeIdRef.current
          && activeIdRef.current === renderedSessionIdRef.current) observeLiveMode(e.mode);
      return;
    }
    // 工作目录切换是进程级（另一端 /cd），与查看哪个会话无关 → 不门控，始终上报
    // 让 App 更新 cwd 面包屑 + 侧栏目录过滤。会话本身不变（对话保留）。
    if (e.type === 'working_dir') {
      onCwdChanged?.(e.working_dir);
      return;
    }
    // AI 自动命名了某个会话：通知 App 更新标题头，无需拉取列表。
    // 实时流是进程级广播，会到达所有 tab；仅当被改名的正是本 tab 正在
    // 查看的会话时才应用，否则会把别的会话的名字盖到当前标题头上。
    if (e.type === 'session_renamed') {
      if (e.session_id === liveSessionIdRef.current) {
        onSessionRenamed?.(e.session_id, e.name);
      }
      return;
    }
    // 会话切换：另一端（webui 新建对话 / TUI /session）创建了新会话，
    // 本端跟随切换——更新 session id 并重置画布。
    // 等待匹配的元数据再加载历史；若实时快照先到，直接采用快照。
    // 重启 SSE 连接以取得新会话的 authoritative snapshot 和 replay window。
    if (e.type === 'session_switched') {
      liveSessionObservationRef.current++;
      setLiveQueue([]);
      // Moving the runtime to another session withdraws its queue, and the
      // answers for the session left behind may never reach this view: what
      // this tab queued comes back to the composer here. Handed over, the
      // session keeps its runtime and the queue runs on there.
      if (e.handed_over) ownQueued.leave();
      else {
        withdrawnRef.current.push(...ownQueued.takeAll(
          new Set(liveQueueRef.current.map((item) => item.client_input_id)),
          liveSessionIdRef.current,
        ));
        flushWithdrawn();
      }
      if (liveSessionIdRef.current !== e.session_id) setGoalProgress(null);
      if (noticeAfterSwitchRef.current?.text === t('browse.switchBusy')) {
        noticeAfterSwitchRef.current = null;
      }
      setSessionSwitchNotice(current => current === t('browse.switchBusy') ? null : current);
      setSwitchRetryTarget(null);
      liveSessionIdRef.current = e.session_id;
      // 本端正是发起此次切换的视图（侧栏切到已存在会话→postLiveSwitchSession→广播
      // 回流），或重复广播：此时我们已经在该会话上、历史也正在/已经加载，绝不能再清空
      // 画布，否则刚 getSession 加载好的历史会被自己的广播回流抹掉（且 sessionId 未变，
      // 加载 effect 不会重跑，history 永远回不来）。仅刷新实时流即可。
      const alreadyViewing = activeIdRef.current === e.session_id;
      activeIdRef.current = e.session_id;
      if (!alreadyViewing) {
        recapAutonomy.current = { goal: false, loop: false };
        notificationTurnActiveRef.current = false;
        turnStartedAtRef.current = null;
        sessionGenerationRef.current += 1;
        onSessionId(e.session_id);
        todoTitlesRef.current.clear();
        resetTodoBatch(true, false);
        replies.discard();
        openAtLatest();
        setMessages([]);
        historyAbortRef.current?.abort();
        historyTailRef.current = null;
        loadedForRef.current = null;
        setInitialHistory('metadata');
        // bot review P2: 切换会话时重置搜索状态,避免残留关键词过滤新会话、matchIdx 超界致计数错乱。
        setSearch('');
        setMatchIdx(0);
        setSearchOpen(false);
        setTokens(null);
        resetSummaryCount();
        setCompactCommand(false);
        setCompacting(false);
        setTurnStats(null);
        setHistoryHint(null);
        setPersistenceWarning(null);
      }
      if (sync) {
        stopLiveStream();
        startLiveStream();
      }
      return;
    }

    // 门控：仅当"当前查看的会话"就是实时会话时，才把实时输出渲染进画布。否则用户
    // 从侧栏打开了另一个历史会话，实时事件不应串进该页面（串进去刷新还会消失）。
    if (
      liveSessionIdRef.current &&
      activeIdRef.current &&
      activeIdRef.current !== liveSessionIdRef.current
    ) {
      liveGapRef.current = true;
      return;
    }

    switch (e.type) {
      case 'history_changed':
        // An undo in the terminal. The snapshot of a new connection replaces
        // the messages here; the context use beside them is read again.
        setUndoRevision(value => value + 1);
        startLiveStream();
        break;

      case 'user': {
        const wasRunning = liveLifecycleRef.current.running;
        if (!wasRunning) {
          // A newly accepted input starts a new turn before the following
          // `state { running: true }` projection necessarily arrives. Retire
          // the previous completed-turn footer at this authoritative boundary.
          setTurnStats(null);
          setTodoPanelVisible(reduceTodoPanelVisibility(
            todoPanelVisibleRef.current,
            { type: 'user_input', hasOpenItems: todoItemsRef.current.some((item) => item.status !== 'completed') },
          ));
        }
        const lifecycle = reduceLiveLifecycle(liveLifecycleRef.current, {
          type: 'input_accepted',
        });
        liveLifecycleRef.current = lifecycle.state;
        setBusy(lifecycle.state.running);
        // A message this tab queued is not waiting any more. A stop may still
        // overtake it, like any message just sent.
        const taken = e.client_input_id ? ownQueued.take(e.client_input_id) : undefined;
        if (taken) rememberSent(e.client_input_id!, taken);
        // Dedup THIS tab's own echo: we already optimistically appended it on send
        // (leaving the landing page instantly). Consume the marker and skip the
        // re-append; a peer's message still falls through and renders.
        const ownEchoIndex = e.client_input_id
          ? pendingSelfEchoRef.current.findIndex((pending) => pending.id === e.client_input_id)
          : e.turn_id == null && pendingSelfEchoRef.current[0]?.text === e.text ? 0 : -1;
        if (ownEchoIndex >= 0) {
          const [echo] = pendingSelfEchoRef.current.splice(ownEchoIndex, 1);
          if (!echo.dropped) {
            if (e.turn_id) bindNavigationTurn('pendingSteerId', echo.id, e.turn_id);
            break;
          }
        }
        // Append the peer's user message + empty assistant placeholder
        cancelInitialHistory();
        // The server names no turn with a message the running one took in. A
        // replay opens with that turn's own message, before any reply here.
        const joinsTurn = wasRunning && replies.current !== undefined && e.turn_id == null;
        const reply = replies.start(e.client_input_id ?? randomId());
        const now = Date.now();
        setMessages((prev) => [
          ...prev,
          { role: 'user', parts: [{ kind: 'text', text: e.text }], images: e.images && e.images.length ? e.images : undefined, ts: now, turnId: e.turn_id, joinsTurn, pendingSteerId: e.client_input_id },
          { role: 'assistant', parts: [], replyId: reply.id, pendingSteerId: e.client_input_id },
        ]);
        break;
      }

      case 'state': {
        setLiveTurnRevision(revision => revision + 1);
        if (e.running && !notificationTurnActiveRef.current) {
          observeTurnStart(recapAutonomy.current.goal || recapAutonomy.current.loop);
        }
        const lifecycle = reduceLiveLifecycle(liveLifecycleRef.current, {
          type: 'state',
          running: e.running,
          stopReason: e.stop_reason,
          message: e.message,
        });
        liveLifecycleRef.current = lifecycle.state;
        const terminal = lifecycle.terminal;
        setBusy(lifecycle.state.running);
        if (!e.running) {
          setCompacting(false);
          // A replayed idle state need not close a locally observed turn.
          // It still invalidates an earlier Busy rejection; clear its carried
          // copy too, or the rollback effect could resurrect it later.
          if (noticeAfterSwitchRef.current?.text === t('browse.switchBusy')) noticeAfterSwitchRef.current = null;
          setSessionSwitchNotice(current => current === t('browse.switchBusy') ? null : current);
          setSwitchRetryTarget(null);
        }
        if (e.running) {
          const goal = goalRef.current;
          const opened = goalRoundRef.current;
          const round = goal?.active && goal.control_id ? goalRoundKey(goal) : null;
          if (round) goalRoundRef.current = round;
          // A replay or autonomous round can start without a user echo. Give
          // it a destination of its own, never the last completed history row.
          if (!replies.current || (round && opened && round !== opened)) {
            cancelInitialHistory();
            const reply = replies.start(randomId());
            setMessages(prev => {
              const opening = goalRoundOpening(goal, opened, prev);
              return [...prev,
                ...(opening?.prompt ? [{ role: 'user' as const, parts: [{ kind: 'text' as const, text: opening.prompt }], ts: Date.now() }] : []),
                { role: 'assistant' as const, parts: [], replyId: reply.id, selfStarted: !opening?.prompt }];
            });
          }
        }
        if (e.running) setTurnStats(null);
        else if (terminal) setTurnStats(completedTurnStats(e.stats, e.stop_reason));
        if (terminal) {
          finishAssistantTurn(liveSessionIdRef.current, e.stop_reason, e.stats,
            recapAutonomy.current.goal || recapAutonomy.current.loop);
          finishTodoTurn();
          if (terminal.discardQueued) {
            // Abnormal terminal (cancel / error): the kernel CLEARS its steer
            // buffer (agent.rs Cancel/Shutdown), so a leftover steer is NOT
            // re-run. Recover its text to the composer instead of stranding the
            // optimistic bubble with no re-run to fill it.
            const steers = restorePendingSteers(false);
            returnQueued();
            pushIncompleteNotice(e.stop_reason, terminal.detail);
            returnWithdrawnSend(steers);
          } else {
            // Normal completion: the kernel re-runs any steer that did not fold
            // as the next turn (agent.rs leftover-steer drain), so drop the
            // pending markers and let that authoritative re-run reconcile the
            // optimistic echo — matching the TUI, which never returns the text to
            // the input. Unconfirmed steers keep their marker; their in-flight
            // receipt lands as `release` (terminal now consumed) and drops it.
            setPendingSteers((pending) => pending.filter((item) => !item.confirmed));
            returnWithdrawnSend();
          }
          replies.finish();
          setLiveApprovals((pending) => pending.filter((request) => request.session_scoped));
          setUserInputReq((current) => retainContinuedUserInput(current, !terminal.discardQueued));
          if (e.stop_reason !== 'policy_denied') setPolicyIntervention(null);
          // 回合结束：计算通知信息并触发浏览器提醒（若守卫通过）。
          finishTurnNotification({
            stopReason: e.stop_reason,
            sessionId: liveSessionIdRef.current ?? undefined,
            message: e.message,
            durationMs: e.stats?.duration_ms,
            dedupeKey: notificationDedupeKey(
              liveSessionIdRef.current ?? undefined,
              e.stop_reason,
              e.stats,
            ),
          });
          // turn 完成后 session 已落盘，通知 App 刷新侧栏列表。
          onLiveTurnDone?.();
        }
        break;
      }
      case 'queue_changed': {
        setLiveQueue(e.items);
        // Deleted, here or in another tab: never answered, so not ours to
        // hand back any more.
        for (const id of e.removed ?? []) ownQueued.delete(id);
        // The runtime lists the queue after answering every withdrawal.
        flushWithdrawn();
        break;
      }
      case 'queue_withdrawn': {
        // The turn before it did not finish by itself: back to the composer,
        // never run. Only this tab's own; the tab that queued it restores it,
        // with the words and pictures the runtime held.
        if (!ownQueued.has(e.client_input_id)) {
          withdrawSend(e.client_input_id);
          break;
        }
        // A runtime left and come back to remembers the words, not the pictures.
        const own = ownQueued.take(e.client_input_id);
        withdrawnRef.current.push({ text: e.text, images: e.images.length ? e.images : own?.images ?? [] });
        break;
      }
      case 'steered': {
        setPendingSteers((pending) => acknowledgeLiveSteers(
          pending,
          e.inputs,
          e.client_input_ids,
        ));
        break;
      }
      case 'error': {
        setCompacting(false);
        const lifecycle = reduceLiveLifecycle(liveLifecycleRef.current, {
          type: 'error',
          message: e.message,
        });
        liveLifecycleRef.current = lifecycle.state;
        pushError(lifecycle.diagnostic ?? e.message);
        break;
      }
      case 'permission_request': {
        // Mark the tool row as waiting for approval (same as non-sync path)
        updateToolInLastAssistant(e.call_id, { status: 'waiting_approval' });
        // Show the PermissionCard for the live session (calls /live/permission via onDecide)
        setLiveApprovals((pending) => pending.some((request) => request.approval_id === e.approval_id) ? pending : [...pending, e]);
        break;
      }
      case 'permission_resolved':
        setLiveApprovals((pending) => pending.filter((request) => request.request_id !== e.request_id));
        break;
      case 'user_input_request': {
        // Show the UserInputCard for the bound live runtime.
        setUserInputReq({ ...e, response_transport: 'live', viewKey: ++userInputVersionRef.current });
        break;
      }
      case 'user_input_resolved': {
        setUserInputReq((current) => resolveUserInputRequest(current, e.request_id));
        break;
      }
      case 'policy_intervention': {
        setPolicyIntervention(e);
        break;
      }
      case 'policy_intervention_resolved': {
        setPolicyIntervention((current) => current?.intervention_id === e.intervention_id ? null : current);
        break;
      }
      case 'policy_intervention_cleared': {
        setPolicyIntervention((current) => current?.intervention_id === e.intervention_id ? null : current);
        break;
      }
      default: {
        const mapped = liveToSSE(e);
        if (mapped) handleEvent(mapped);
        // 工具结果到达即代表该工具的审批已被处理（本端或对端 TUI 批准后工具已执行），
        // 清掉与之对应的残留审批卡片（call_id 匹配才清，避免误删尚未处理的其它请求）。
        if (e.type === 'tool_result') {
          setLiveApprovals((pending) => pending.filter((request) => resolvePendingAfterDecision(request, e.id)));
        }
        break;
      }
    }
  }

  // ── Sync toggle: start / stop the live stream ──
  /** Bring the terminal to the session shown here, which so far runs beside it. */
  function takeTerminalAlong() {
    const sid = activeIdRef.current;
    if (!sid) return;
    const epoch = syncEpoch.current;
    const generation = sessionGenerationRef.current;
    const current = () => epoch === syncEpoch.current && generation === sessionGenerationRef.current;
    postLiveSwitchSession(sid, 'now')
      .then((result) => {
        if (!current()) return;
        if (result.ok && result.forkedFrom && result.sessionId) {
          noticeAfterSwitchRef.current = { sessionId: result.sessionId, text: t('sync.sessionForked') };
          setSessionSwitchNotice(noticeAfterSwitchRef.current.text);
          onSessionId(result.sessionId);
        } else if (!result.ok) {
          setSessionSwitchNotice(result.activeTurn ? t('sync.followBusy') : t('sync.switchFailed', { error: result.error ?? '' }));
        }
        // The runtime this page streamed from was handed over — and may be gone
        // even when the terminal then refused to move.
        startLiveStream();
      })
      .catch((error) => {
        if (!current()) return;
        // The reply was lost, not necessarily the move: the snapshot tells.
        if (relayUnavailable(error)) setRelayWaiting(true);
        else setSessionSwitchNotice(t('sync.switchFailed', { error: String(error) }));
        startLiveStream();
      });
  }

  function toggleSync() {
    if (compactingRef.current || compactCommandRef.current) return;
    if (sync && terminalView === 'beside') { takeTerminalAlong(); return; }
    setSync((prev) => {
      const next = !prev;
      if (next) {
        const attach = syncAttachDisposition(
          busyRef.current,
          chatRecoveryRef.current,
        );
        if (!attach.allowed) {
          pushCommandNotice(t('sync.stopBeforeAttach'));
          return prev;
        }
      }
      if (!next) {
        const detach = liveDetachDisposition(
          liveLifecycleRef.current.running || busyRef.current,
        );
        if (!detach.allowed) {
          pushReplyNotice(t('sync.stopBeforeDetach'));
          return prev;
        }
      }
      if (next) {
        setLiveSnapshotReady(false);
        // 重新开启同步：先让已绑定的 Coding Runtime 恢复当前会话，再读取 live hub 快照。
        const sid = activeIdRef.current;
        if (sid) {
          const epoch = syncEpoch.current;
          const generation = sessionGenerationRef.current;
          const current = () => epoch === syncEpoch.current && generation === sessionGenerationRef.current;
          postLiveSwitchSession(sid, 'now')
            .then((result) => {
              if (!current()) return;
              if (!result.ok) {
                if (result.activeTurn) {
                  setSync(false);
                  setSessionSwitchNotice(t('browse.switchBusy'));
                  return;
                }
                throw new Error(result.error ?? 'live runtime rejected the session switch');
              }
              // The runtime is on a copy now: follow it, or this page would
              // keep naming the original while every message lands in the copy.
              if (result.forkedFrom && result.sessionId) {
                noticeAfterSwitchRef.current = { sessionId: result.sessionId, text: t('sync.sessionForked') };
                setSessionSwitchNotice(noticeAfterSwitchRef.current.text);
                onSessionId(result.sessionId);
              }
              startLiveStream();
            })
            .catch((error) => {
              if (!current()) return;
              if (relayUnavailable(error)) {
                setRelayWaiting(true);
                startLiveStream();
                return;
              }
              setSync(false);
              setSessionSwitchNotice(t('sync.switchFailed', { error: String(error) }));
              reportFailure(t('sync.switchFailed', { error: String(error) }));
            });
        } else {
          startLiveStream();
        }
      } else {
        stopLiveStream(true);
      }
      return next;
    });
  }

  /** Stamp the assistant when the turn actually finishes. The optimistic
   *  placeholder intentionally has no clock, keeping reply completion distinct
   *  from the user's submission time. */
  function stampLastAssistantCompletion(ts = Date.now(), stopReason?: string, scope = activeIdRef.current,
    recapKey?: string, turnDuration?: number) {
    const replyId = replies.current?.id;
    if (!replyId) return;
    const viewport = scrollRef.current;
    const readingProcess = processReadIntent.current && viewport
      && viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight > BOTTOM_SLACK;
    if (!atBottomRef.current || readingProcess) {
      const groups = turnProcesses(messagesRef.current);
      const group = groups.get(messagesRef.current.length - 1);
      const key = `${scope}/${group?.key}`;
      if (group) setProcessExpanded(prev => (prev[key] ?? stepsListed.current) === true ? prev : { ...prev, [key]: 'words' });
    }
    processReadIntent.current = false;
    setMessages((prev) => {
      for (let index = prev.length - 1; index >= 0; index -= 1) {
        if (prev[index].role !== 'assistant' || prev[index].replyId !== replyId) continue;
        const next = prev.slice();
        next[index] = { ...next[index], ts: next[index].ts ?? ts, turnStop: stopReason ?? next[index].turnStop, turnDuration, parts: settlePendingToolParts(next[index].parts) };
        if (recapKey) next[index].recapKey = recapKey;
        return next;
      }
      return prev;
    });
  }

  // 命令输出以独立 system 消息追加进转录，与 assistant 消息分离。
  // 若流式 assistant 回复正在进行（busy），把 notice 插到它之前，
  // 让流式正文和工具更新的目标气泡留在末尾。
  // A failure the person has to see. The history hint alone is drawn only over
  // an empty conversation, and a synced page always carries the terminal's —
  // so a refused send used to flash its bubble and vanish without a word.
  function reportFailure(text: string) {
    setHistoryHint(text);
    pushCommandNotice(text, false, 'error');
  }

  /** `/chat` queue after a turn that did not finish by itself: the words go
   *  back to the composer (issue #1909), never run and never dropped. Whether
   *  there were any. */
  function returnQueued(): boolean {
    const pending = queuedRef.current;
    if (pending.length === 0) return false;
    setQueued([]);
    restoreDraft(
      pending.map((item) => item.text).join('\n'),
      pending.flatMap((item) => item.images ?? []),
    );
    return true;
  }

  /** Put the queued messages the runtime handed back into the composer at
   *  once, in the order they were queued. */
  function flushWithdrawn() {
    const back = withdrawnRef.current;
    if (back.length === 0) return;
    withdrawnRef.current = [];
    const restored = back.map((item) => item.text).join('\n');
    setInput((current) => {
      const next = handBackDraft(current, handedBackHeadRef.current, restored);
      handedBackHeadRef.current = next.head;
      return next.input;
    });
    restoreImages(back.flatMap((item) => item.images));
    pushCommandNotice(t('chat.queueReturned'));
  }

  /** `/live`: hand the message to the shared runtime's queue (issue #1909). */
  async function queueLive(text: string, images: ImageData[]) {
    const id = 'web-' + randomId();
    ownQueued.set(id, text, images, activeIdRef.current);
    setQueueSending((count) => count + 1);
    setLiveQueue((items) => items.some((item) => item.client_input_id === id)
      ? items
      : [...items, { client_input_id: id, text, images: images.length }]);
    const requestGeneration = sessionGenerationRef.current;
    try {
      const receipt = await postLiveQueue(
        text,
        images.length ? images : undefined,
        provider ?? undefined,
        activeIdRef.current,
        id,
      );
      if (receipt.disposition !== 'queued') {
        // Nothing to wait for any more: it went out now, echoed by the server
        // like any message, and like any message a stop may still overtake it. A
        // steer into a turn another send opened first is not echoed until the
        // model takes it, so it stays with the queued ones until then.
        if (receipt.disposition === 'started') {
          const own = ownQueued.take(id);
          if (own) rememberSent(id, own);
        }
        setLiveQueue((items) => items.filter((item) => item.client_input_id !== id));
      }
    } catch (error) {
      ownQueued.delete(id);
      if (requestGeneration !== sessionGenerationRef.current) return;
      setLiveQueue((items) => items.filter((item) => item.client_input_id !== id));
      if (error instanceof ApiCallError && error.status === 413) {
        showOversizedDraft(text, images);
        return;
      }
      if (error instanceof RelayRejectedError) {
        restoreRelayDraft(text, images, error);
        return;
      }
      if (relayUnavailable(error)) {
        restoreUncertainDraft(text, images);
        return;
      }
      if (restoreRejectedImage(error, text, images)) return;
      restoreDraft(text, images);
      reportFailure(failureMessage(error));
    } finally {
      setQueueSending((count) => count - 1);
    }
  }

  async function actOnLiveQueued(id: string, action: 'steer' | 'remove') {
    try {
      const applied = await postLiveQueueAction(id, action, liveSessionIdRef.current);
      if (applied && action === 'remove') {
        ownQueued.delete(id);
        setLiveQueue((items) => items.filter((item) => item.client_input_id !== id));
      }
    } catch (error) {
      pushCommandNotice(t('chat.queueActionFailed', { msg: String(error) }));
    }
  }

  // Only bridge explicit re-pairing in this tab. A new route, a different
  // session, or an editor with new content always requires a manual choice.
  const [previousDraft, setPreviousDraft] = useState(() => hasRelayPairing() ? takeRelayDraft() : null);
  const [routeTag, setRouteTag] = useState<string | null>(null);
  useEffect(() => {
    if (hasRelayPairing()) void relayRouteTag().then(setRouteTag);
  }, []);
  useLayoutEffect(() => {
    if (!hasRelayPairing()) return;
    const save = (event: Event) => {
      const owned = (!input || draft.owner === sessionId) && attachments.every(item => item.owner === sessionId);
      const value = input || pendingImages.length ? {
        text: input, images: pendingImages, routeTag, session: owned ? sessionId : null,
        uncertain: attachError === t('sync.deliveryUnknown'),
      } : previousDraft;
      if (value && !saveRelayDraft(value)) (event as CustomEvent<Promise<boolean>[]>).detail.push(ask({ title: t('auth.relay.pair'),
        body: t('sync.discardConfirm'), confirmLabel: t('auth.relay.pair'), cancelLabel: t('common.cancel') }));
    };
    window.addEventListener(BEFORE_REPAIR, save);
    return () => window.removeEventListener(BEFORE_REPAIR, save);
  }, [draft, attachments, sessionId, previousDraft, routeTag, attachError, t]);
  function recoverPreviousDraft() {
    if (!previousDraft) return;
    restoreDraft(previousDraft.text, previousDraft.images);
    if (previousDraft.uncertain) setAttachError(t('sync.deliveryUnknown'));
    setPreviousDraft(null);
  }
  useEffect(() => {
    if (!previousDraft || !routeTag || restoring || (sync && !liveSnapshotReady)) return;
    if (sessionId && previousDraft.session === sessionId && previousDraft.routeTag === routeTag
        && !input && !attachments.length) recoverPreviousDraft();
  }, [previousDraft, routeTag, restoring, sync, liveSnapshotReady, sessionId, input, attachments]);

  function restoreDraft(text: string, images: ImageData[]) {
    setInput((current) => [text, current].filter(Boolean).join('\n'));
    restoreImages(images);
  }

  // The daemon rejects these before a turn or queue entry exists. Keep the
  // picture with the original words, even if a new draft is already in progress.
  function restoreRejectedImage(error: unknown, text: string, images: ImageData[]) {
    const message = error instanceof Error ? error.message : String(error);
    if (!images.length || !message.startsWith(IMAGE_REJECTED)) return false;
    restoreDraft(text, images);
    const reason = message.slice(IMAGE_REJECTED.length);
    // The daemon answers in its own language, which need not be this page's.
    if (reason === 'no vision model configured' || reason === '没有配置识图模型') {
      setAttachError(t('attach.visionRequired'));
    } else {
      setAttachError(t('attach.visionFailed', { reason }));
    }
    return true;
  }

  function restoreUncertainDraft(text: string, images: ImageData[]) {
    restoreDraft(text, images);
    setAttachError(t('sync.deliveryUnknown'));
  }

  function restoreRelayDraft(text: string, images: ImageData[], error: RelayRejectedError) {
    restoreDraft(text, images);
    if (error.code === 'daemon_busy') {
      setAttachError(t('sync.relayBusy'));
      return;
    }
    setAttachError(t('sync.relayNotSent'));
    // A half-open SSE subscription can look connected after a laptop wakes.
    // Reuse the existing reconnect loop, including its generation fence.
    if (sync && reconnectTimerRef.current === null) {
      setRelayWaiting(true);
      startLiveStream();
    }
  }

  function showOversizedDraft(text: string, images: ImageData[]) {
    restoreDraft(text, images);
    setAttachError(t(images.length ? 'attach.requestTooLarge' : 'chat.requestTooLarge'));
  }

  function pushCommandNotice(text: string, contextSummary = false, tone?: 'error') {
    setMessages((prev) => {
      const last = prev[prev.length - 1];
      const insertBeforeBusyAssistant = !!(last && last.role === 'assistant' && busyRef.current);
      // Recovery / active-check failures re-fire on every session load and every
      // blocked send attempt; skip a notice already sitting in the trailing
      // notice run so an unreachable daemon can't stack a wall of identical rows
      // (the reported "刷了一屏"). The run resets once real content follows, so a
      // genuine later repeat still shows.
      if (isDuplicateTrailingNotice(prev, text, insertBeforeBusyAssistant)) return prev;
      const note: Message = { role: 'system', parts: [{ kind: 'notice', text, tone }], ts: Date.now(), contextSummary };
      // Keep an in-flight streaming assistant reply as the last element so
      // tool and text updates still target the current assistant.
      if (insertBeforeBusyAssistant) {
        return [...prev.slice(0, -1), note, last];
      }
      return [...prev, note];
    });
  }

  const slashCommandMap = useMemo(() => buildCommandMap(FRONTEND_COMMANDS), []);

  // A later session visit or live observation supersedes this async reload.
  async function reloadSessionTranscript(id: string, signal?: AbortSignal) {
    const projectHash = activeSession?.project_hash;
    if (!projectHash) return;
    const generation = sessionGenerationRef.current;
    const liveObservation = liveSessionObservationRef.current;
    const replyRevision = replies.revision;
    try {
      const detail = await getSessionPage(projectHash, id, signal);
      if (!signal?.aborted && activeIdRef.current === id
          && sessionGenerationRef.current === generation
          && liveSessionObservationRef.current === liveObservation
          && replies.revision === replyRevision && !busyRef.current) {
        cancelInitialHistory();
        setServerHistory({ session: id, cursor: detail.history_older, baseline: detail.history_older });
        updateSummaryCount(detail.summary_count);
        replies.discard();
        setMessages(restoreSessionMessages(detail));
      }
    } catch { /* refresh failure is non-fatal; the notice still gives feedback */ }
  }

  // ── Shared mode / provider switch helpers ──────────────────────────────────
  // Defined in render scope (not memoized) so they always close over the latest
  // modeState / sync. Both call sites — ModeSelector.onChange / slashHandlers
  // and ModelSelector.onChange / slashHandlers — call these directly.

  /** Initiate a mode switch. onConfirmed is called with the server-confirmed
   *  mode after the backend round-trip completes (used by slash commands to
   *  emit a notice with the ACTUAL confirmed mode, not the requested one). */
  function switchMode(m: ApprovalMode, onConfirmed?: (confirmed: ApprovalMode) => void) {
    const beforeMode = chatTurnMode ?? modeState.confirmedMode;
    const current = chatTurnMode ? { ...modeState, displayMode: chatTurnMode } : modeState;
    const nextState = beginModeSwitch(current, m);
    if (nextState === current) return;
    const session = sessionId;
    if (session && session !== activeIdRef.current) {
      pushCommandNotice(t('modeBindings.noSession'));
      return;
    }
    if (!sync && busyRef.current && !session) {
      pushCommandNotice(t('modeBindings.runningUnchanged'));
      return;
    }
    if (hasRelayPairing()) modelSwitchRequest.current++;
    setModeState(nextState);
    const selectedBefore = providerRef.current;
    const knownEffort = reasoningEffort?.provider === selectedBefore ? reasoningEffort.effort : undefined;
    const generation = sessionGenerationRef.current;
    let sentRequest: string | null = null;
    void modeRequests.change(
      () => generation === sessionGenerationRef.current && sync === syncRef.current
        && session === renderedSessionIdRef.current && (!session || session === activeIdRef.current),
      async () => knownEffort !== undefined ? knownEffort
        : (!sync && selectedBefore ? (await getModels()).find(model => model.provider === selectedBefore)?.reasoning_effort ?? null : null),
      beforeEffort => {
        const running = busyRef.current;
        const request = requestIdRef.current;
        if (!sync && running && (!session || !request || request === session)) {
          throw new RunningModeUnchanged();
        }
        sentRequest = !sync && running ? request : null;
        return postModeSelection(m, {
          independent: !sync, previous_mode: beforeMode, running, persist: m !== 'bypass',
          ...(session ? {session_id: session} : {}),
          ...(!sync && running && request ? {request_id: request} : {}),
          ...(selectedBefore ? {current_model: {model: selectedBefore, reasoning_effort: beforeEffort}} : {}),
          ...(prePlanModel.current ? {return_model: prePlanModel.current} : {}),
        });
      },
      (result, beforeEffort) => {
        if (!sync && result.selection) {
          if (result.mode === 'plan' && selectedBefore) prePlanModel.current = {model: selectedBefore, reasoning_effort: beforeEffort};
          providerRef.current = result.selection.model;
          setProvider(result.selection.model);
          providerPinnedRef.current = true;
          confirmedProviderRef.current = result.selection.model;
          setReasoningEffort({provider: result.selection.model, effort: result.selection.reasoning_effort});
        }
        if (result.warning) pushCommandNotice(t('modeBindings.notKept', {error: result.warning}));
        if (result.selection) pushCommandNotice(t('modeBindings.changed', {mode: result.mode, model: result.selection.model, effort: result.selection.reasoning_effort ?? t('effort.default')}));
        if (result.mode === 'bypass') setModelNotice(t('modeBindings.autoSessionOnly'));
        // Saved for every other place atomcode starts, not for this page alone.
        else if (!result.warning) setModelNotice(t('modeBindings.savedAsDefault', { mode: t(`mode.${result.mode}`) }));
        if (beforeMode === 'plan') prePlanModel.current = null;
        if (!sync && sentRequest && sentRequest === requestIdRef.current && busyRef.current) setChatTurnMode(result.mode);
        setModeState(cur => completeModeSwitch(cur, result.mode));
        onConfirmed?.(result.mode);
      },
      error => {
        setModeState(cur => failModeSwitch(cur));
        pushCommandNotice(error instanceof RunningModeUnchanged
          ? t('modeBindings.runningUnchanged') : t('modeBindings.failed', {error: String(error)}));
      },
    );
  }

  /** Queue a default-model write behind earlier selections so the latest choice wins. */
  function queueDefaultModelSave(name: string, generation: number, epoch: number) {
    const save = defaultModelSaveRef.current
      .catch(() => {})
      .then(() => {
        if (latestProviderSelectionRef.current !== name) return;
        return setDefaultModel(name);
      })
      .then(() => {});
    defaultModelSaveRef.current = save.catch(() => {});
    void save.catch(error => {
      if (latestProviderSelectionRef.current !== name
          || generation !== sessionGenerationRef.current
          || epoch !== syncEpoch.current) return;
      pushCommandNotice(t('cmd.model.notKept', { error: String(error) }));
    });
  }

  /** Switch the active provider and notify the backend when in sync mode. */
  function switchProvider(name: string) {
    if (modeState.pendingMode) { pushCommandNotice(t('modeBindings.switching')); return; }
    setModelNotice('');
    latestProviderSelectionRef.current = name;
    const intent = ++providerIntentRef.current;
    const switchGeneration = sessionGenerationRef.current;
    const switchEpoch = syncEpoch.current;
    const remote = sync && hasRelayPairing();
    // Keep the last confirmed model visible during relay retries. A subsequent
    // selection must never roll back to an earlier, rejected optimistic value.
    providerPinnedRef.current = !remote;
    if (!sync) {
      providerRef.current = name;
      confirmedProviderRef.current = name;
      setProvider(name);
      queueDefaultModelSave(name, switchGeneration, switchEpoch);
      void getModeModels().then(info => {
        const binding = info.bindings[modeState.displayMode === 'plan' ? 'plan' : 'build'];
        if(binding.model || binding.reasoning_effort)pushCommandNotice(t('modeBindings.temporaryNotice'));
      }).catch(() => {});
      return;
    }
    const generation = switchGeneration;
    if (!remote) {
      providerRef.current = name;
      setProvider(name);
    }
    const epoch = switchEpoch;
    const current = () => intent === providerIntentRef.current
      && generation === sessionGenerationRef.current
      && epoch === syncEpoch.current && syncRef.current;
    let relayAttempt = 0;
    // Only these explicit relay rejections happen before forwarding. Never
    // replay a POST after an ambiguous network failure or a newer selection.
    async function select() {
      if (!current()) return;
      const attempt = ++modelSwitchRequest.current;
      relayAttempt = attempt;
      for (const delay of [250, 750]) {
        try {
          return await postLiveProvider(name, sessionId);
        } catch (error) {
          if (!(error instanceof RelayRejectedError)) throw error;
          await new Promise(resolve => window.setTimeout(resolve, delay));
          if (!current() || attempt !== modelSwitchRequest.current) return;
        }
      }
      return postLiveProvider(name, sessionId);
    }
    const queued = liveProviderQueueRef.current
      .catch(() => {})
      .then(() => select());
    liveProviderQueueRef.current = queued.then(() => {}, () => {});
    void queued.then((res) => {
      if (!res) return;
      const sameScope = switchGeneration === sessionGenerationRef.current
        && switchEpoch === syncEpoch.current && syncRef.current;
      const relayVersionCurrent = !remote || relayAttempt === modelSwitchRequest.current
        || providerRef.current === name;
      if (res.ok && sameScope && relayVersionCurrent) confirmedProviderRef.current = name;
      if (res.ok && res.warning
          && latestProviderSelectionRef.current === name
          && relayVersionCurrent
          && switchGeneration === sessionGenerationRef.current
          && switchEpoch === syncEpoch.current) {
        pushCommandNotice(t('cmd.model.notKept', { error: res.warning }));
      }
      if (!current()) return;
      if (res.ok) {
        if (sameScope && relayVersionCurrent) {
          providerRef.current = name;
          setProvider(name);
        }
        return;
      }
      // Rejected (e.g. a turn is running): undo the optimistic selection and unpin
      // so the selector resumes following the runtime's authoritative model.
      const confirmed = confirmedProviderRef.current;
      if (confirmed) {
        providerRef.current = confirmed;
        setProvider(confirmed);
      }
      providerPinnedRef.current = false;
      pushCommandNotice(res.activeTurn ? t('cmd.model.syncBusy') : (res.error ?? t('cmd.model.syncBusy')));
    }).catch((error) => {
      if (!current()) return;
      const confirmed = confirmedProviderRef.current;
      if (confirmed) {
        providerRef.current = confirmed;
        setProvider(confirmed);
      }
      providerPinnedRef.current = false;
      if (error instanceof RelayRejectedError) setModelNotice(t('cmd.model.rejected'));
      else if (relayUnavailable(error)) setModelNotice(t('cmd.model.unconfirmed'));
      else reportFailure(failureMessage(error));
    });
  }

  const [specPicker,setSpecPicker]=useState<string|null>(null);
  useLayoutEffect(()=>setSpecPicker(null),[sessionId,browseSession?.id]);
  const [specActionBusy,setSpecActionBusy]=useState(false);
  useLayoutEffect(()=>setSpecActionBusy(false),[sessionId]);
  function updateSpecState(seq:number,pinned:boolean) {
    setMessages(current=>current.map(message=>message.sourceSeq===seq?{...message,specPinned:pinned}:message));
  }
  async function chooseMessageSpec(message:Message) {
    if(!sessionId||busyRef.current||specActionBusy)return;
    if(!message.sourceSeq){setSpecPicker('list');return;}
    if(!message.specPinned){setSpecPicker('show '+message.sourceSeq);return;}
    const generation=sessionGenerationRef.current;
    setSpecActionBusy(true);
    try {
      await taskSpecs(sessionId,'unpin '+message.sourceSeq);
      if(generation===sessionGenerationRef.current)updateSpecState(message.sourceSeq,false);
    } catch(error){if(generation===sessionGenerationRef.current)pushCommandNotice(String(error));}
    finally{if(generation===sessionGenerationRef.current)setSpecActionBusy(false);}
  }
  // Live input acquires an event identity after persistence. Enrich only an
  // exactly matching ordered user projection, never an isolated text match.
  useEffect(()=>{
    if(!sync||busy||!sessionId||!activeSession?.project_hash)return;
    const controller=new AbortController();
    void getSessionPage(activeSession.project_hash,sessionId,controller.signal).then(detail=>{
      if(controller.signal.aborted)return;
      const originals=detail.messages.filter(message=>message.role==='user'&&!message.synthetic&&!isInternalHistoryUserMessage(message.content??'',message.synthetic));
      setMessages(current=>{
        const users=current.filter(message=>message.role==='user');
        const offset=users.length-originals.length;
        if(!originals.length||offset<0||users.slice(offset).some((message,index)=>message.sourceSeq!=null?message.sourceSeq!==originals[index].source_seq:messageText(message)!==stripVisionAnnotation(originals[index].content??'')))return current;
        let index=0;
        return current.map(message=>{
          if(message.role!=='user')return message;
          const original=originals[index++-offset];
          return original?{...message,sourceSeq:original.source_seq,specPinned:original.task_spec_pinned}:message;
        });
      });
    }).catch(()=>{});
    return ()=>controller.abort();
  },[sync,busy,sessionId,activeSession?.project_hash]);

  const slashHandlers: SlashHandlers = useMemo(
    () => ({
      // setMode: 委托给 switchMode；notice 用后端确认的模式（非请求的模式）。
      setMode: (m) => {
        switchMode(m, (confirmed) => pushCommandNotice(t('cmd.mode.done', { mode: confirmed })));
      },
      openModelPicker: () => setModelMenu({ query: '' }),
      // A whole id or name, or any part of one: one match switches, several are
      // offered to pick from.
      setProvider: (name) => {
        const models = modelsRef.current;
        const found = models?.length ? namedModel(models, name) : 'several';
        // With no list to look in yet, the menu waits for it on that name.
        if (found === 'several') setModelMenu({ query: name });
        else if (found === 'none') pushCommandNotice(t('cmd.model.unknown', { name }));
        else switchProvider(found.provider);
      },
      // changeDir: 直接调 api.ts 的 changeDir（POST /cd），并把新目录上报给 App。
      changeDir: async (path) => {
        const res = await changeDir(path);
        if (res.success) {
          invalidateSkills();
          onCwdChanged?.(res.current_dir);
          pushCommandNotice(t('cmd.cd.done', { dir: res.current_dir }));
        } else {
          pushCommandNotice(res.message);
        }
      },
      // openSessionSidebar: 侧栏开关状态在 App，Chat 无此 prop。
      openSessionSidebar: () => { pushCommandNotice(t('cmd.resume.openHint')); },
      // reloadConfig: POST /config/reload。
      reloadConfig: async () => {
        const result = await postConfigReload();
        invalidateSkills();
        pushCommandNotice(result.live_provider_sync?.message ?? t('cmd.reload.done'));
      },
      openSlashSkillsMenu: (query = '') => {
        // Open a pure SKILLS browser (not the full '/' command list — that's what
        // made running /skills look like it "reset to /"). Preserve an explicit
        // /skills query so typing and selecting remain in the skills browser.
        // Opening refreshes skills; an already open browser can refresh explicitly.
        const text = query ? `/skills ${query}` : '/';
        setInput(text);
        setSlashQuery(query);
        setSlashIndex(0);
        setSlashSkillsOnly(true);
        if (slashOpen) void refreshSkills();
        setSlashOpen(true);
        requestAnimationFrame(() => {
          const ta = textareaRef.current;
          if (!ta) return;
          ta.focus();
          ta.setSelectionRange(text.length, text.length);
          ta.style.height = 'auto';
          ta.style.height = Math.min(ta.scrollHeight, 160) + 'px';
        });
      },
      openPage: onOpenPage,
      notice: (text) => pushCommandNotice(text),
      recap: recapNow,
      submitPrompt: (text) => {
        if (busyRef.current && syncRef.current) { void queueLive(text, []); return; }
        if (busyRef.current) {
          setQueued((q) => [
            ...q,
            {
              id: queueIdRef.current++,
              owner:draft.owner === sessionId ? sessionId : null,
              text,
              approvalMode: modeState.confirmedMode,
            },
          ]);
          return;
        }
        void deliver(text, [], modeState.confirmedMode);
      },
      execServerCommand: async (command, arg) => {
        if (command === 'goal') {
          if (!arg || ['help', '?', '-h', '--help'].includes(arg)) {
            pushCommandNotice(t('cmd.goal.usage'));
            return;
          }
          if (!sync || !sessionId || sessionId !== liveSessionIdRef.current) {
            pushCommandNotice(t('cmd.goal.requiresSync'));
            return;
          }
          const goal = goalProgress && ['pursuing', 'paused', 'paused_at_cap'].includes(goalProgress.phase)
            ? goalProgress : null;
          if (['status', 'state', 'progress', '状态'].includes(arg)) {
            pushCommandNotice(goal?.condition ? t('cmd.goal.current', { condition: goal.condition }) : t('cmd.goal.none'));
            return;
          }
          if (['recheck', 'report', 'questions', '__app_arm'].includes(arg) || /^answer(?:\s|$)/.test(arg)) {
            pushCommandNotice(t('cmd.goal.usage'));
            return;
          }
          const action = arg === 'pause' ? 'pause'
            : ['stop', 'off', 'clear', 'cancel', 'reset', 'none'].includes(arg) ? 'remove' : null;
          const generation = sessionGenerationRef.current;
          try {
            if (action) {
              if (!goal?.control_id) {
                pushCommandNotice(t('cmd.goal.none'));
                return;
              }
              await postLiveGoalAction(sessionId, goal.control_id, action);
            } else {
              if (busyRef.current) {
                pushCommandNotice(t('cmd.session.busy'));
                return;
              }
              await postLiveGoalStart(sessionId, arg);
            }
          } catch (error) {
            if (generation === sessionGenerationRef.current) {
              pushCommandNotice(t('cmd.goal.failed', { msg: error instanceof Error ? error.message : String(error) }));
            }
          }
          return;
        }
        if (command === 'fork') {
          if (arg.trim()) { pushCommandNotice('Usage: /fork'); return; }
          try { if (!onForkSession) throw new Error(t('cmd.fork.unavailable')); await onForkSession(); } catch (error) { pushCommandNotice(String(error)); }
          return;
        }
        if (command === 'followup') {
          if (!sessionId) { pushCommandNotice(t('cmd.persona.unavailable')); return; }
          const generation = sessionGenerationRef.current;
          try {
            const value = await followUp(sessionId, arg);
            if (generation !== sessionGenerationRef.current) return;
            pushCommandNotice(arg.trim().startsWith('history') ? value.prompt ?? '' : value.execution_id ? t('cmd.followup.new', {id:value.execution_id, spec:JSON.stringify(value.new_session, null, 2)}) : value.prompt !== null ? t('cmd.followup.pending', {prompt:value.prompt}) : t(arg.trim()==='clear' ? 'cmd.followup.cleared' : 'cmd.followup.none'));
          } catch (error) {
            if (generation === sessionGenerationRef.current) pushCommandNotice(failureMessage(error));
          }
          return;
        }
        if (command === 'hooks') { setHooksOpen(true); return; }
        if (command === 'context' && arg.trim() === 'persona') {
          if (!sessionId) { pushCommandNotice(t('cmd.persona.unavailable')); return; }
          const generation = sessionGenerationRef.current;
          try {
            const {persona} = await getLivePersona(sessionId);
            if (generation !== sessionGenerationRef.current) return;
            if (!persona) { pushCommandNotice(t('cmd.persona.unavailable')); return; }
            const source = persona.source === 'builtin' ? 'cmd.persona.builtin' : persona.source === 'config' ? 'cmd.persona.config' : persona.source === 'explicit' ? 'cmd.persona.explicit' : 'cmd.persona.host';
            const appended = persona.appended === true ? 'cmd.persona.yes' : persona.appended === false ? 'cmd.persona.no' : 'cmd.persona.unknown';
            pushCommandNotice(`${t(source)} · ${t(appended)}\n\n${persona.text}`);
          } catch {
            if (generation === sessionGenerationRef.current) pushCommandNotice(t('cmd.persona.unavailable'));
          }
          return;
        }

        const commandGeneration = sessionGenerationRef.current;
        const SESSION_MUTATING = new Set(['undo', 'compact']);
        if (SESSION_MUTATING.has(command)) {
          if (busyRef.current) { pushCommandNotice(t('cmd.session.busy')); return; }
          if (sync) {
            if (command === 'compact') {
              const target = liveSessionIdRef.current;
              if (!target || target !== activeIdRef.current) {
                pushCommandNotice(t('cmd.compact.syncNoRuntime'));
                return;
              }
              setCompactCommand(true);
              try {
                const { accepted } = await postLiveCompact(target, arg);
                if (!accepted && commandGeneration === sessionGenerationRef.current) {
                  pushCommandNotice(t('cmd.compact.syncNoRuntime'));
                }
              } catch (e) {
                if (commandGeneration === sessionGenerationRef.current) {
                  pushCommandNotice(failureMessage(e));
                }
              } finally {
                if (commandGeneration === sessionGenerationRef.current) setCompactCommand(false);
              }
              return;
            }
            pushCommandNotice(t('cmd.session.syncUnsupported'));
            return;
          }
        }
        const isCompact = command === 'compact';
        if (isCompact) setCompactCommand(true);
        try {
          let res: CommandResult;
          try {
            res = await postCommand({
              command,
              arg,
              session_id: sessionId ?? undefined,
              working_dir: cwd ?? undefined,
              project_hash: activeSession?.project_hash ?? undefined,
              provider: provider ?? undefined,
            });
          } catch (e) {
            if (isCompact && commandGeneration !== sessionGenerationRef.current) return;
            pushCommandNotice(failureMessage(e));
            return;
          }
          if (isCompact && commandGeneration !== sessionGenerationRef.current) return;
          if (res.kind === 'error') { pushCommandNotice(res.message); return; }
          if (res.kind === 'undo') {
            if (res.undone > 0) setUndoRevision(value => value + 1);
            if (res.undone > 0 && sessionId) await reloadSessionTranscript(sessionId);
            pushCommandNotice(res.undone > 0 ? t('cmd.undo.done', { n: res.undone }) : t('cmd.undo.none'));
            return;
          }
          if (res.kind === 'remember') { pushCommandNotice(res.text ?? t('cmd.remember.done', { scope: res.scope })); return; }
          if (res.kind === 'quality') { pushCommandNotice(res.text); return; }
          if (res.kind === 'memory_action') { pushCommandNotice(res.text); return; }
          if (res.kind === 'forget') { pushCommandNotice(res.text ?? t('cmd.forget.done', { n: res.removed.length })); return; }
          if (res.kind === 'memory') {
            if (res.text !== undefined) { pushCommandNotice(res.text); return; }
            const lines = [...res.global.map((e) => `[global] ${e}`), ...res.project.map((e) => `[project] ${e}`), ...(res.local ?? []).map((e) => `[local] ${e}`)];
            pushCommandNotice(lines.length ? `${t('cmd.memory.header')}\n${lines.join('\n')}` : t('cmd.memory.empty'));
            return;
          }
          if (res.kind === 'compact') {
            if (res.applied) {
              if (sessionId) await reloadSessionTranscript(sessionId);
              if (commandGeneration !== sessionGenerationRef.current) return;
            }
            for (const notice of commandCompactNotices(res, t)) pushCommandNotice(notice);
            return;
          }
          if (res.kind === 'context') {
            pushCommandNotice(
              t('cmd.context.body', {
                used: res.used_tokens, msgs: res.total_messages,
                pct: Math.round(res.utilization * 100),
                window: res.ctx_window, name: res.ctx_name,
              })
            );
            return;
          }
          if (res.kind === 'whoami') {
            pushCommandNotice(res.logged_in
              ? t('cmd.whoami.body', { name: res.name ?? res.username ?? '', user: res.username ?? '', email: res.email ?? '—' })
              : t('cmd.whoami.none'));
            return;
          }
          if (res.kind === 'status') {
            pushCommandNotice(res.text);
            return;
          }
          if (res.kind === 'config') { pushCommandNotice(t('cmd.config.body', { path: res.path, provider: res.provider || '—' })); return; }
          if (res.kind === 'diff') { pushCommandNotice(res.stat.trim() ? res.stat : t('cmd.diff.clean')); return; }
          if (res.kind === 'cost') { pushCommandNotice(t('cmd.cost.body', { tokens: res.total_tokens, turns: res.turn_count })); return; }
          if (res.kind === 'todo') {
            if (!res.items.length) { pushCommandNotice(t('cmd.todo.empty')); return; }
            const mark = (s: string) => (s === 'completed' ? '[x]' : s === 'in_progress' ? '[~]' : '[ ]');
            pushCommandNotice(`${t('cmd.todo.header')}\n${res.items.map((i) => `${mark(i.status)} ${i.content}`).join('\n')}`);
            return;
          }
        } finally {
          if (isCompact && commandGeneration === sessionGenerationRef.current) setCompactCommand(false);
        }
      },
      t,
    }),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [t, modeState, chatTurnMode, sync, onCwdChanged, onForkSession, slashSkills, slashLoading, slashOpen, sessionId, draft.owner, cwd, activeSession, provider, messages.length, goalProgress],
  );

  function pushReplyNotice(text: string, tone: 'error' | 'warning' | 'info' = 'info', reason?: string,
    saidAlready: (messages: Message[]) => boolean = () => false) {
    replies.flush();
    const update = replyNotice(replies.current, { kind: 'notice', text, tone, reason });
    if (update) setMessages(previous => saidAlready(previous) ? previous : update(previous));
  }

  function pushError(message: string) {
    const text = sessionHeldElsewhere(message) ? t('chat.sessionInUse') : t('chat.error', { msg: message });
    pushReplyNotice(text, 'error', message);
  }

  function pushIncompleteNotice(stopReason: string | undefined, detail: string) {
    // Nothing was generated, and the words are back in the composer.
    if (withdrawnSendRef.current) return;
    // The row of a turn that did something already says it was stopped.
    if (stopReason === 'cancelled') pushReplyNotice(t('chat.stoppedByUser'), 'info', undefined, messages => {
      const turn = turnProcesses(messages).get(messages.length - 1);
      return Boolean(turn && hasProcessRow(turn));
    });
    else {
      const why = incompleteReason(stopReason, detail, Boolean(replies.current?.errors.size));
      if (why) pushReplyNotice(t('chat.incomplete', { msg: 'key' in why ? t(why.key) : why.text }), 'warning', detail);
    }
  }

  function pushRateLimitedToLastAssistant(text: string) {
    setMessages((prev) => {
      if (prev.length === 0) return prev;
      const last = prev[prev.length - 1];
      if (last.role !== 'assistant') return prev;
      // Each retry reports again; the newest one is the state worth showing.
      const kept = last.parts[last.parts.length - 1]?.kind === 'rate_limited' ? last.parts.slice(0, -1) : last.parts;
      const parts: MsgPart[] = [...kept, { kind: 'rate_limited', text }];
      return [...prev.slice(0, -1), { ...last, parts }];
    });
  }

  function updateToolInLastAssistant(
    id: string,
    update: Partial<ToolRow>,
  ) {
    setMessages((prev) => {
      if (prev.length === 0) return prev;
      const last = prev[prev.length - 1];
      if (last.role !== 'assistant') return prev;
      const parts = last.parts.map((p) =>
        p.kind === 'tool' && p.tool.id === id
          ? { kind: 'tool' as const, tool: { ...p.tool, ...update } }
          : p,
      );
      return [...prev.slice(0, -1), { ...last, parts }];
    });
  }

  function addToolToLastAssistant(tool: ToolRow) {
    setMessages((prev) => {
      if (prev.length === 0) return prev;
      const last = prev[prev.length - 1];
      if (last.role !== 'assistant') return prev;
      // Dedup by call_id: a tool_start re-delivered (e.g. a leaked /live
      // subscription replays the turn) must update the existing row, not append
      // a duplicate. See lib/toolRows.upsertToolPart.
      return [...prev.slice(0, -1), { ...last, parts: upsertToolPart(last.parts, tool) }];
    });
  }

  function handleEvent(event: SSEEvent) {
    // Buffered reply text must land on screen before whatever follows it: tool
    // rows, approval cards, artifacts and terminals all keep their order.
    if (event.type !== 'text' && event.type !== 'artifact_content') replies.flush();
    switch (event.type) {
      case 'context_compacting':
        setCompacting(event.active, event.elapsed_ms, event.utilization);
        for (const notice of liveCompactNotices(event, t)) pushCommandNotice(notice);
        break;
      case 'context_summary':
        setCompacting(false);
        updateSummaryCount(event.count, event.record);
        break;
      case 'input_withdrawn':
        if (requestIdRef.current) withdrawSend(requestIdRef.current);
        break;

      case 'turn_started':
        notifyChatRuntimeChanged(activeIdRef.current);
        break;
      case 'runtime_info':
        rememberRuntimeModel({ provider: event.provider, model: event.model });
        providerRef.current = event.provider;
        confirmedProviderRef.current = event.provider;
        setProvider(event.provider);
        break;
      case 'session_assigned':
        // Bind a brand-new `/chat` conversation before model/provider work can
        // fail or the SSE transport can disappear. Mark the current canvas as
        // already loaded so the App state update cannot replace the optimistic
        // first turn with an empty history fetch.
        activeIdRef.current = event.session_id;
        loadedForRef.current = event.session_id;
        onSessionId(event.session_id);
        break;
      case 'command_output':
        pushCommandNotice(event.text);
        break;

      case 'text':
        setModelPhase('replying');
        replies.push(event.content);
        break;

      case 'reasoning':
        setModelPhase('waiting');
        // 推理内容不渲染（沿用既有行为）；三点 loading 覆盖整个回合，
        // 推理事件不再切换闪烁光标。
        break;

      case 'tool_start': {
        setModelPhase('waiting');
        const argsStr = formatArgs(event.arguments);
        if (isTodoTool(event.name)) {
          pendingTodoCallsRef.current.set(event.id, { name: event.name, args: argsStr });
          stageTodoCall(event.id, event.name, argsStr);
        }
        addToolToLastAssistant({
          id: event.id,
          name: event.name,
          args: argsStr,
          detail: formatToolDetail(event.name, argsStr, todoTitlesRef.current),
          intent: toolIntent(argsStr),
          status: 'pending',
        });
        break;
      }

      case 'tool_output':
      case 'tool_progress':
        setMessages((prev) => {
          const last = prev[prev.length - 1];
          if (last?.role !== 'assistant') return prev;
          const parts = event.type === 'tool_output'
            ? appendToolOutput(last.parts, event.chunk)
            : updateToolProgress(last.parts, event.id, event.progress);
          return parts === last.parts ? prev : [...prev.slice(0, -1), { ...last, parts }];
        });
        break;

      case 'tool_result':
        {
          const pending = pendingTodoCallsRef.current.get(event.id);
          if (pending) settleTodoCall(event.id, event.success);
          if (pending && event.success) setTodoSourceRevision(value => value + 1);
          pendingTodoCallsRef.current.delete(event.id);
        }
        updateToolInLastAssistant(event.id,
          completedToolPatch(event.success, event.output, event.images, event.duration_ms, event.diff_stats));
        // 工具已执行完 → 其审批必已解决，清掉 /chat 残留的同 call_id 审批卡片。
        onPermissionResolved?.(event.id);
        break;

      case 'tokens':
        setTokens({
          prompt: event.prompt,
          completion: event.completion,
          total: event.total,
        });
        break;

      case 'permission_resolved':
        onPermissionResolved?.(event.call_id, event.approval_id);
        break;

      case 'permission_request':
        // Mark the tool row as waiting for approval
        updateToolInLastAssistant(event.call_id, {
          status: 'waiting_approval',
        });
        onPermission(event as PermissionRequestEvent);
        break;

      case 'user_input_request':
        setUserInputReq({ ...event, response_transport: 'chat', viewKey: ++userInputVersionRef.current });
        break;

      case 'user_input_resolved':
        setUserInputReq((current) => resolveUserInputRequest(current, event.request_id));
        break;

      case 'policy_intervention':
        setPolicyIntervention(event);
        break;

      case 'done': {
        setCompacting(false);
        if (event.stats?.turn_id && requestIdRef.current) {
          bindNavigationTurn('chatRequestId', requestIdRef.current, event.stats.turn_id);
        }
        // Every terminal keeps successful todo changes and drops unresolved previews.
        finishAssistantTurn(event.session_id, event.stop_reason, event.stats);
        finishTodoTurn();
        // 标记这是本 Chat 自己产生的会话 id，避免下面的 useEffect 误把当前对话清空，
        // 并标记其历史「已就位」（就是当前画布），防止 project_hash 回填后重新加载覆盖。
        activeIdRef.current = event.session_id;
        loadedForRef.current = event.session_id;
        if (event.stop_reason === 'cancelled') {
          todoCacheRef.current.set(event.session_id, []);
        }
        onSessionId(event.session_id);
        const terminal = classifyChatDone({
          stopReason: event.stop_reason,
          message: event.message,
        });
        if (terminal.discardQueued) {
          // An abnormal terminal preserves the partial transcript, but queued
          // input was composed under the assumption that this turn succeeded.
          // Never execute it automatically after an incomplete turn.
          returnQueued();
          pushIncompleteNotice(event.stop_reason, terminal.detail);
        }
        transitionChatRecovery({ type: 'authoritative_terminal' });
        setBusy(false);
        setTurnStats(completedTurnStats(event.stats, event.stop_reason));
        returnWithdrawnSend();
        onPermissionResolved?.(null); // 回合结束：兜底清掉任何残留审批卡片
        setUserInputReq(null);
        if (event.stop_reason !== 'policy_denied') setPolicyIntervention(null);
        finishTurnNotification({
          stopReason: event.stop_reason,
          sessionId: event.session_id,
          message: event.message,
          durationMs: event.stats?.duration_ms,
          dedupeKey: notificationDedupeKey(
            event.session_id,
            event.stop_reason,
            event.stats,
          ),
        });
        break;
      }

      case 'stopped':
        setCompacting(false);
        // Stop execution without discarding the committed plan.
        stampLastAssistantCompletion(Date.now(), 'cancelled');
        finishTodoTurn();
        transitionChatRecovery({ type: 'authoritative_terminal' });
        setBusy(false);
        returnQueued(); // 用户中止：排队消息退回输入框，不自动发送
        onPermissionResolved?.(null);
        setUserInputReq(null);
        finishTurnNotification({
          stopReason: 'cancelled',
          sessionId: activeIdRef.current ?? undefined,
        });
        break;

      case 'error':
        // A diagnostic can precede more output or an authoritative done.
        pushError(event.message);
        break;

      case 'provider_retry':
        setModelPhase('retrying');
        // Presentation only: the server retains ownership of retries and termination.
        setMessages(prev => {
          const last = prev[prev.length - 1];
          if (!last || last.role !== 'assistant') return prev;
          return [...prev.slice(0, -1), { ...last,
            retryDiagnostics: [...(last.retryDiagnostics ?? []), event.message] }];
        });
        break;

      case 'warning':
        // 非致命提示（如"已自动压缩上下文"）：渲染成淡色 notice 行 —— 不染红、不并进
        // 回复文本、不结束回合（任务继续）。对齐 TUI 的黄色 "!" 提示。
        pushReplyNotice(event.message, 'warning', event.message);
        break;

      case 'persistence_warning':
        setPersistenceWarning(event.message);
        break;

      case 'rate_limited': {
        // 限流暂停：渲染成暗色中性卡片，非红色 error 样式；保留已完成内容，不结束回合。
        // auto_resuming=true → WaitAndRetry (kernel will sleep then retry)
        // A CodingPlan verdict carries window data (a reset time AND/OR a window
        // label); the kernel's generic default (an external-model / non-CodingPlan
        // 429) carries NEITHER. So only claim "5h window exhausted" for a real
        // CodingPlan quota — otherwise a generic "限流（HTTP 429）". Mirrors the TUI/CLI.
        const time = event.reset_at_display;
        const isCodingPlan = !!time || !!event.reset_label;
        const secs = event.secs_until_reset;
        // Bare compact h/m/s (locale-neutral), then wrap in a localized suffix so the
        // English notice doesn't leak a Chinese "（还有 …）" fragment.
        const durRaw = secs == null ? '' :
          secs >= 3600 ? `${Math.floor(secs / 3600)}h${Math.floor((secs % 3600) / 60)}m` :
          secs >= 60 ? `${Math.floor(secs / 60)}m` : `${secs}s`;
        const dur = durRaw ? t('chat.rateLimited.remaining', { dur: durRaw }) : '';
        let text: string;
        if (event.auto_resuming) {
          text = event.secs_until_reset ? t('chat.rateLimited.waiting', { secs: String(event.secs_until_reset) }) : t('chat.rateLimited.retrying');
        } else if (!isCodingPlan) {
          // Generic 429 (external model / no CodingPlan window data): must NOT be
          // dressed up as a CodingPlan quota exhaustion. Surface the provider's OWN
          // reason when present (e.g. an external model's "余额不足…请充值").
          const reason = event.server_message?.trim() ? `：${event.server_message.trim()}` : '';
          text = `${t('chat.rateLimited.generic')}${reason}${dur} · ${t('chat.rateLimited.hint')}`;
        } else if (time) {
          text = `${t('chat.rateLimited.paused', { time })} · ${t('chat.rateLimited.hint')}`;
        } else {
          // CodingPlan window (label present) with no wall-clock reset time.
          text = `${t('chat.rateLimited.pausedNoTime')}${dur} · ${t('chat.rateLimited.hint')}`;
        }
        pushRateLimitedToLastAssistant(text);
        break;
      }

      // Artifact events: the daemon's ArtifactDetector strips fenced code blocks
      // (and HTML/SVG) from TextDelta and emits them as separate artifact_* events.
      // Without handling these, the code content is silently lost in the WebUI.
      // The fences the daemon stripped are put back as the block streams, so a
      // long file is on screen while it is written and survives a stop halfway.
      case 'artifact_start':
        setModelPhase('replying');
        artifactLineOpenRef.current = false;
        replies.push('\n```' + (event.language ?? '') + '\n');
        replies.flush();
        break;
      case 'artifact_content':
        if (!event.content) break;
        artifactLineOpenRef.current = !event.content.endsWith('\n');
        replies.push(event.content);
        break;
      case 'artifact_end':
        // The body already ends its own last line, except where the reply was cut.
        replies.push((artifactLineOpenRef.current ? '\n' : '') + '```\n');
        replies.flush();
        break;

      default:
        // Ignore tool_batch, etc.
        break;
    }
  }

  // 实际投递一条消息（同步 / 常规两条路径）；busy 由各自的事件流复位。
  async function deliver(
    text: string,
    images: ImageData[],
    approvalMode: ApprovalMode = modeState.confirmedMode,
    onAccepted?: () => void,
  ): Promise<boolean> {
    if (awaitingSession || !chatRecoveryPolicy(chatRecoveryRef.current).allowSend) {
      pushCommandNotice(t('chat.recoveryBlocked'));
      return false;
    }
    // Actually sending a message (immediate OR drained from the queue) re-engages
    // auto-follow — the user wants to see their message + the reply. Placed HERE, not in
    // sendMessage, so merely QUEUEING a message while reading history doesn't yank them.
    setHistoryTarget(null); setHistoryReset(value => value + 1);
    setHistoryDisplay({ active: false, showLive: true, liveStart: 0 });
    navScrollIntent.current.interact();
    scrollRestorationRef.current?.interact();
    atBottomRef.current = true;
    setShowJumpBtn(false);
    const startsNewTurn = !busyRef.current;
    const turnAnchorId = startsNewTurn ? randomId() : undefined;
    if (turnAnchorId) {
      turnAnchorRef.current = turnAnchorId;
      setTimelineStart(null);
    }
    if (startsNewTurn) {
      // A read still under way goes on, and puts the conversation above this turn.
      historyTailRef.current ??= turnAnchorId ?? null;
      setInitialHistory(state => state === 'metadata' ? 'ready' : state);
      setTurnStats(null);
      setTodoPanelVisible(reduceTodoPanelVisibility(
        todoPanelVisibleRef.current,
        { type: 'user_input', hasOpenItems: todoItemsRef.current.some((item) => item.status !== 'completed') },
      ));
    }
    // 本会话首条消息：用消息前 10 字做临时标题，立刻通知 App 乐观插入侧栏，
    // 让会话「一发送就出现在左侧」。回合 done 后列表刷新会换成后端自动命名。
    if (!optimisticFiredRef.current && messages.length === 0) {
      optimisticFiredRef.current = true;
      const title = (text.split('\n')[0]?.trim() ?? '').slice(0, 10);
      if (title) onOptimisticSession?.(title);
    }

    if (sync) {
      // ── Sync path: send to /live/message. Optimistically append the user
      //    message NOW so the view leaves the "new conversation" landing page
      //    immediately (the server `user` echo — which keeps OTHER tabs in sync —
      //    only arrives after VL preprocessing, so waiting for it leaves the
      //    sender stuck on the empty page). Our own echo is deduped in the `user`
      //    case via `pendingSelfEchoRef`.
      const steering = busyRef.current;
      setBusy(true);
      // 回合起点只记录一次（steer 不重置）：供终态通知计算 durationMs。
      if (!steering) {
        observeTurnStart(recapAutonomy.current.goal || recapAutonomy.current.loop);
      }
      const now = Date.now();
      const pendingSteer: PendingLiveSteer = {
        id: randomId(),
        text,
        images: images.length ? images : undefined,
        confirmed: false,
      };
      pendingSelfEchoRef.current.push({ id: pendingSteer.id, text });
      rememberSent(pendingSteer.id, { text, images });
      const reply = replies.start(pendingSteer.id);
      setMessages((prev) => [
        ...prev,
        {
          role: 'user',
          parts: [{ kind: 'text', text }],
          images: images.length ? images : undefined,
          ts: now,
          joinsTurn: steering,
          pendingSteerId: pendingSteer.id,
          turnAnchorId,
        },
        { role: 'assistant', parts: [], replyId: reply.id, pendingSteerId: pendingSteer.id },
      ]);
      // Register before the HTTP round-trip. A very fast round boundary can
      // emit `steered` on SSE before the submit response reaches this tab.
      setPendingSteers((pending) => [...pending, pendingSteer]);
      const requestGeneration = sessionGenerationRef.current;
      try {
        const submittedProvider = provider;
        const receipt = await postLiveMessage(
          text,
          images.length ? images : undefined,
          provider ?? undefined,
          activeIdRef.current,
          pendingSteer.id,
        );
        if (requestGeneration === sessionGenerationRef.current && receipt.disposition === 'started' && receipt.turn_id > 0) {
          bindNavigationTurn('pendingSteerId', pendingSteer.id, receipt.turn_id);
        }
        if (shouldApplySteerProviderFallback(
          submittedProvider,
          providerRef.current,
          receipt.providerChangeApplied,
          receipt.provider,
        )) {
          // A mid-turn message is a steer and cannot reload the runtime provider.
          // Follow the daemon's authoritative provider instead of leaving the
          // selector pinned to a model that never became active.
          providerRef.current = receipt.provider;
          confirmedProviderRef.current = receipt.provider;
          setProvider(receipt.provider);
          providerPinnedRef.current = false;
          pushCommandNotice(t('cmd.model.syncBusy'));
        }
        // The receipt is authoritative. Reconcile from the lifecycle's observed
        // terminal — NOT the transient `running` flag, which is false for a tab
        // that attached mid-turn. A `steered` submit is never bounced back to the
        // composer: the runtime folds it, or (if the turn already ended) re-runs
        // it as the next turn, matching the TUI.
        const outcome = reconcileSteerReceipt(receipt.disposition, liveLifecycleRef.current);
        if (outcome === 'confirm') {
          setPendingSteers((pending) => pending.map((item) => (
            item.id === pendingSteer.id ? { ...item, confirmed: true } : item
          )));
        } else {
          // 'clear': a new turn began; the submit IS that turn's input.
          // 'release': the steer raced the turn terminal; the runtime re-runs it
          //   as the next turn, so drop the marker and defer to that re-run.
          setPendingSteers((pending) => pending.filter((item) => item.id !== pendingSteer.id));
        }
      } catch (error) {
        if (requestGeneration !== sessionGenerationRef.current) return false;
        // The HTTP response may be lost even after an authoritative SSE echo.
        const echoIndex = pendingSelfEchoRef.current.findIndex(
          (pending) => pending.id === pendingSteer.id,
        );
        if (echoIndex < 0 && relayUnavailable(error)) {
          setPendingSteers(pending => pending.filter(item => item.id !== pendingSteer.id));
          return true;
        }
        if (echoIndex >= 0) pendingSelfEchoRef.current.splice(echoIndex, 1);
        sentRef.current.delete(pendingSteer.id);
        const continuingId = steering && busyRef.current ? replies.current?.id : undefined;
        if (reply.id !== continuingId) replies.finish(reply);
        setMessages(prev => withoutPendingInputs(prev, new Set([pendingSteer.id]), continuingId));
        setPendingSteers((pending) => pending.filter((item) => item.id !== pendingSteer.id));
        if (!steering) {
          setBusy(false);
          notificationTurnActiveRef.current = false;
          turnStartedAtRef.current = null;
        }
        if (error instanceof ApiCallError && error.status === 413) {
          showOversizedDraft(text, images);
          return false;
        }
        if (error instanceof RelayRejectedError) {
          restoreRelayDraft(text, images, error);
          return false;
        }
        if (relayUnavailable(error)) {
          returnQueued();
          restoreUncertainDraft(text, images);
          return false;
        }
        if (restoreRejectedImage(error, text, images)) return false;
        returnQueued();
        // No longer pending means its echo came: it was taken, and handed back it
        // would be sent twice.
        if (steering || echoIndex >= 0) restoreDraft(text, images);
        reportFailure(failureMessage(error));
        return false;
      }
      // 消息发出后延迟刷新侧栏列表，给后端落盘时间；
      // turn 完成后 state(running=false) 会再刷一次确保更新。
      setTimeout(() => onLiveTurnDone?.(), 200);
      return true;
    }

    // ── Normal path ──
    setBusy(true);
    // 回合起点只记录一次：供终态通知计算 durationMs。
    observeTurnStart();
    // 消息发出后延迟刷新侧栏列表，给后端落盘时间；
    // done 事件中 onSessionId 会再刷一次确保更新。
    setTimeout(() => onLiveTurnDone?.(), 200);

    // The turn now has its own explicit approval mode. A late startup GET
    // must not claim a different mode while this request is running.
    modeRequests.invalidate();
    setChatTurnMode(approvalMode);
    const requestId = randomId();
    rememberSent(requestId, { text, images });
    const reply = replies.start(requestId);
    setMessages((prev) => [
      ...prev,
      {
        role: 'user', parts: [{ kind: 'text', text }], images: images.length ? images : undefined,
        ts: Date.now(), turnAnchorId, chatRequestId: requestId,
      },
      { role: 'assistant', parts: [], replyId: reply.id, chatRequestId: requestId },
    ]);

    const controller = new AbortController();
    abortRef.current = controller;
    requestIdRef.current = requestId;
    const requestGeneration = sessionGenerationRef.current;
    let keepStopAlias = false;
    let started = false;
    let imageRejected = false;
    let diagnostic: string | undefined;
    let completed = false;
    const requestedSessionId = sessionId;

    try {
      const body = {
        message: text,
        ...(requestedSessionId ? { session_id: requestedSessionId } : {}),
        request_id: requestId,
        ...(cwd ? { working_dir: cwd } : {}),
        ...(provider ? { provider } : {}),
        ...(images.length ? { images } : {}),
        approval_mode: approvalMode,
        ...(reasoningEffort?.provider===provider ? {reasoning_effort:reasoningEffort.effort??'default'}:{}),
      };

      await streamChat(
        body,
        (event) => {
          if (
            isCurrentChatStream(
              requestId,
              requestGeneration,
              requestIdRef.current,
              sessionGenerationRef.current,
              controller.signal.aborted,
            )
          ) {
            if (completed || imageRejected) return;
            if (event.type === 'turn_started') {
              started = true;
              onAccepted?.();
            }
            if (!started && !imageRejected && event.type === 'error' && images.length &&
                event.message.startsWith(IMAGE_REJECTED)) {
              imageRejected = true;
              setMessages(prev => prev.filter(message => message.chatRequestId !== requestId));
              transitionChatRecovery({ type: 'authoritative_terminal' });
              setBusy(false);
              notificationTurnActiveRef.current = false;
              turnStartedAtRef.current = null;
              returnQueued();
              restoreRejectedImage(event.message, text, images);
              return;
            }
            if (event.type === 'error') diagnostic = event.message;
            if (event.type === 'done' || event.type === 'stopped') completed = true;
            handleEvent(event);
            if (completed) replies.finish(reply);
          }
        },
        controller.signal,
      );
      // /chat can close with only an error (e.g. failed admission). Preserve
      // that existing failure path at EOF, never at the first diagnostic.
      if (!completed && !imageRejected && diagnostic !== undefined && replies.current === reply) {
        replies.flush();
        setCompacting(false);
        stampLastAssistantCompletion(Date.now(), 'error');
        resetTodoBatch(false);
        transitionChatRecovery({ type: 'authoritative_terminal' });
        setBusy(false);
        returnQueued();
        onPermissionResolved?.(null);
        setUserInputReq(null);
        finishTurnNotification({ stopReason: 'error', sessionId: activeIdRef.current ?? undefined, message: diagnostic });
      }
    } catch (err: unknown) {
      const stillCurrent = isCurrentChatStream(
        requestId,
        requestGeneration,
        requestIdRef.current,
        sessionGenerationRef.current,
        controller.signal.aborted,
      );
      const aborted = err instanceof Error && err.name === 'AbortError';
      if (stillCurrent && !started && err instanceof RelayRejectedError) {
        setMessages(prev => prev.filter(message => message.chatRequestId !== requestId));
        setBusy(false);
        notificationTurnActiveRef.current = false;
        turnStartedAtRef.current = null;
        returnQueued();
        restoreRelayDraft(text, images, err);
        return false;
      }
      if (stillCurrent && err instanceof ApiCallError && err.status === 413) {
        setMessages((prev) => prev.filter((message) => message.chatRequestId !== requestId));
        setBusy(false);
        notificationTurnActiveRef.current = false;
        turnStartedAtRef.current = null;
        showOversizedDraft(text, images);
        return false;
      }
      if (stillCurrent && requestedSessionId && err instanceof ApiCallError && err.status === 409 && err.code === 'session_busy') {
        // Admission rejected this request. Only the session alias addresses the
        // existing operation. Keep the rejected prompt available to send again.
        keepStopAlias = true;
        requestIdRef.current = requestedSessionId;
        transitionChatRecovery({ type: 'active_check_succeeded', active: true });
        setMessages((prev) => prev.filter((message) => message.chatRequestId !== requestId));
        setBusy(false);
        returnQueued();
        notificationTurnActiveRef.current = false;
        turnStartedAtRef.current = null;
        restoreDraft(text, images);
        reportFailure(t('chat.sessionBusy'));
        return false;
      }
      if (!aborted && stillCurrent) {
        // Transport loss is not a turn terminal. Keep the request alias so the
        // user can retry the existing stop protocol, but release the visual
        // busy state and prohibit sends/queue drain until recovery is explicit.
        keepStopAlias = true;
        transitionChatRecovery({ type: 'transport_lost' });
        const msg = failureMessage(err);
        pushReplyNotice(msg, 'error', msg);
      }
      if (stillCurrent) {
        setBusy(false);
        returnQueued(); // 连接错误：与 stopped/error 一致，排队消息退回输入框
        if (!aborted && !started && relayUnavailable(err)) restoreUncertainDraft(text, images);
        // 中止/连接错误时流被掐断，不会再有 done/stopped 事件 → 兜底清掉审批卡片，
        // 否则点「停止」时若正挂着审批卡片，它会一直残留。
        onPermissionResolved?.(null);
        setUserInputReq(null);
        setPolicyIntervention(null);
      }
    } finally {
      replies.finish(reply);
      if (abortRef.current === controller) {
        abortRef.current = null;
        setCompacting(false);
      }
      if (
        requestIdRef.current === requestId &&
        sessionGenerationRef.current === requestGeneration &&
        !keepStopAlias
      ) requestIdRef.current = null;
    }
    return !keepStopAlias && !imageRejected;
  }

  function sendMessage() {
    promptHistoryRef.current.reset();
    promptHistoryRevision.current++;
    const text = input.trim();
    const images = pendingImages;
    if (!text && images.length === 0) return;
    if (awaitingSession || (sync && relayWaiting) || !chatRecoveryPolicy(chatRecoveryRef.current).allowSend) return;

    const parsed = parseSlashCommand(text);
    if (images.length > 0 && parsed?.name === 'goal') {
      pushCommandNotice(t('cmd.goal.noImages'));
      return;
    }
    // 斜杠命令拦截：命中已知命令则执行且不作为聊天发送。带图时不拦截其他命令。
    if (images.length === 0) {
      if (parsed && slashCommandMap.has(parsed.name)) {
        // Preserve the existing command gate: this fix only makes ordinary
        // prompts queueable while a turn is active.
        if (modeState.pendingMode || heldByCompaction()) return;
        setInput('');
        if (textareaRef.current) textareaRef.current.style.height = 'auto';
        setSlashOpen(false);
        setHistoryHint(null);
        void dispatchSlashCommand(text, slashCommandMap, slashHandlers)
          .catch((e) => pushCommandNotice(failureMessage(e)));
        return;
      }
    }

    const name = parseSlashCommand(text)?.name;
    const selected = selectedPlugin.current;
    const plugin = selected?.command.name === name && selected
      ? selected.command : pluginCommands.find(c => c.name === name);
    if (plugin && !slashCommandMap.has(plugin.name) && !slashSkills?.some(s => s.name === plugin.name)) {
      if ((!sync && !busy && !idleMenu.current) || !sessionId || (selected?.command === plugin && (selected.sync !== sync || selected.session !== sessionId || selected.generation !== sessionGenerationRef.current))) {
        pushCommandNotice(t('chat.recoveryBlocked'));
        return;
      }
      if (images.length && !plugin.acceptsAttachments) { pushCommandNotice(t('cmd.plugin.textOnly')); return; }
      if (images.some(image => !['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(image.media_type))) {
        pushCommandNotice(t('cmd.plugin.imageFormats'));
        return;
      }
      const ids = sessionAttachmentIds(attachments, sessionId);
      if (!ids) { pushCommandNotice(t('chat.recoveryBlocked')); return; }
      if (modeState.pendingMode || heldByCompaction()) return;
      const generation = sessionGenerationRef.current;
      const show = (message: string) => {
        if (syncRef.current === sync && renderedSessionIdRef.current === sessionId && sessionGenerationRef.current === generation && message) pushCommandNotice(message);
      };
      const decorators = !images.length && text === '/'+plugin.name && draft.owner === sessionId
        ? browserCatalog?.entries.filter(entry => entry.state === 'active' && entry.decorations.includes(plugin.name)) : undefined;
      if (decorators?.length) {
        if (activePopup) return;
        if (decorators.length !== 1) { show('Multiple DSH plugins decorate /'+plugin.name); return; }
        const assets = decorators[0].assets;
        if (!assets.generation || !assets.digest) { show(t('chat.recoveryBlocked')); return; }
        selectedPlugin.current = {session:sessionId, sync, generation, command:plugin};
        setSlashOpen(false);
        const invocation = {name:plugin.name, assets, draft, session:sessionId, sync, generation, command:plugin,
          finish(consumed:boolean,error?:string) {
            if (popupRef.current !== invocation) return;
            popupRef.current = undefined;
            setPopup(null);
            if (error) show(error);
            if (consumed) {
              updateDraft(current => current === draft ? editComposerDraft(current,sessionId,'') : current);
              selectedPlugin.current = null;
              textareaRef.current?.focus();
            }
          }};
        setPopup(invocation);
        return;
      }
      const submission = draft.owner === sessionId ? {session:sessionId, sync, generation, name:plugin.name, acceptsAttachments:plugin.acceptsAttachments, draft, attachmentIds:ids} : null;
      setSubmissionSnapshot(submission);
      const args = input.trimStart().slice(plugin.name.length + 1);
      selectedPlugin.current = null;
      setInput('');
      setAttachments([]);
      setAttachError(null);
      setSlashOpen(false);
      const menu = idleMenu.current ?? undefined;
      idleMenu.current = null;
      const run = menu ? {session:sessionId, menu, controller:new AbortController(), refreshHistory:false} : null;
      if (run) menuRun.current = run;
      const pending = runPluginCommand(sessionId, plugin, args, sync, menu, run ? {
        signal:run.controller.signal,
        onEvent:event => {
          if (menuRun.current !== run || renderedSessionIdRef.current !== sessionId) return;
          if (event.type !== 'resolved') setMenuPrompts(items => [...items, event]);
          else setMenuPrompts(items => items.filter(item => item.approval_id !== event.approval_id));
        },
      } : undefined, images);
      void pending.then(async message => {
        if (run?.refreshHistory && menuRun.current === run && !busyRef.current) {
          await reloadSessionTranscript(sessionId, run.controller.signal);
        }
        show(message);
      }).catch(e => {
        if (!run?.controller.signal.aborted) show(e instanceof Error ? e.message : String(e));
      }).finally(() => {
        setSubmissionSnapshot(current => current === submission ? null : current);
        if (run && menuRun.current === run) { menuRun.current = null; setMenuPrompts([]); notifyChatRuntimeChanged(sessionId); }
      });
      return;
    }

    // Active turns accept ordinary input before transient mode/compaction
    // gates: /chat queues it for the next turn and /live treats it as a steer.
    // Those gates only prevent starting a new idle turn.
    const disposition = activeTurnSubmissionDisposition(
      busyRef.current,
      syncRef.current,
      Boolean(modeState.pendingMode),
      compactCommandRef.current || compactingRef.current,
    );
    if (disposition === 'blocked') { heldByCompaction(); return; }
    // With no model set up the message could only fail. It stays in the box,
    // and the menu says how to get one.
    if (modelsRef.current?.length === 0 && !busyRef.current && !runtimeModelRef.current?.model) { setModelMenu({ query: '' }); return; }

    // 清空输入框（无论立即发送还是排队）。
    setInput('');
    setAttachments([]);
    setAttachError(null);
    // 重置输入框高度：清空 value 不会复位之前 auto-resize 撑高的内联 height
    if (textareaRef.current) textareaRef.current.style.height = 'auto';
    setHistoryHint(null);

    // Read the synchronous projection, not the render closure: an SSE state
    // transition and a click/Enter can land before Preact commits a frame.
    if (disposition === 'live-queue') {
      void queueLive(text, images);
      return;
    }
    if (disposition === 'queue') {
      setQueued((q) => [
        ...q,
        {
          id: queueIdRef.current++,
          owner:draft.owner === sessionId ? sessionId : null,
          text,
          images: images.length ? images : undefined,
          approvalMode: modeForQueuedPrompt(modeState),
        },
      ]);
      return;
    }

    // `deliver` itself distinguishes a live steer from a new live turn.
    // For an idle turn this is an ordinary send; for active `/live` it is steer.
    const ids = sessionId && sessionAttachmentIds(attachments, sessionId);
    const submission = sessionId && ids && (!input || draft.owner === sessionId)
      ? {session:sessionId, sync, generation:sessionGenerationRef.current, draft, attachmentIds:ids} : null;
    setSubmissionSnapshot(submission);
    const settled = () => setSubmissionSnapshot(current => current === submission ? null : current);
    // Standalone streams acknowledge acceptance at TurnStarted. The live
    // endpoint returns its native submit/steer receipt directly from deliver.
    void deliver(text, images, modeState.confirmedMode, settled).finally(settled);
  }

  // 当前回合结束(done)后，依次发送排队消息；stopped/error/连接错误已清空队列。
  useEffect(() => {
    if (
      busy ||
      awaitingSession || relayWaiting || compacting || queued.length === 0 ||
      modeState.pendingMode ||
      !chatRecoveryPolicy(chatRecoveryRef.current).allowQueueDrain
    ) return;
    const next = queued[0];
    setQueued((q) => q.slice(1));
    void deliver(next.text, next.images ?? [], next.approvalMode);
    // deliver 为组件内函数声明，闭包始终取最新渲染值；仅以 busy/queued 触发。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [busy, awaitingSession, relayWaiting, compacting, queued, modeState.pendingMode, chatRecovery]);

  function handleKeyDown(e: KeyboardEvent) {
    // Safari/WebKit and a few desktop IMEs can report keyCode=229 while
    // `isComposing` is false. Never let menu navigation or Enter-to-send steal
    // a key that still belongs to the IME candidate window.
    if (composingRef.current || e.isComposing || e.keyCode === 229) return;

    // 斜杠菜单导航（使用与渲染层一致的合并列表：本地命令 + 远程技能）
    if (slashOpen) {
      const mergedItems = slashItems;
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        // Never below 0: on an empty list `length - 1` is -1, and the skills
        // arriving afterwards would leave Enter reading `mergedItems[-1]`.
        setSlashIndex((i) => Math.max(0, Math.min(i + 1, mergedItems.length - 1)));
        keepInView(slashRef);
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        setSlashIndex((i) => Math.max(i - 1, 0));
        keepInView(slashRef);
        return;
      }
      if (e.key === 'Enter' && mergedItems.length > 0) {
        e.preventDefault();
        // The list can change under the index (the skills land after the menu
        // opened), so the lit row is clamped into it rather than trusted.
        const at = Math.min(Math.max(slashIndex, 0), mergedItems.length - 1);
        pickSlashItem(mergedItems[at]);
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        setSlashOpen(false);
        return;
      }
    }

    // @ 菜单导航
    if (atOpen) {
      if (atMenuLoading && (e.key === 'Enter' || e.key === 'Tab')) {
        e.preventDefault();
        return;
      }
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setAtIndex((i) => Math.max(0, Math.min(i + 1, atRows.length - 1)));
        keepInView(atRef);
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        setAtIndex((i) => Math.max(i - 1, 0));
        keepInView(atRef);
        return;
      }
      // Enter/Tab：目录→进入，文件→选定。Tab 便于逐级深入。
      if ((e.key === 'Enter' || e.key === 'Tab') && atRows.length > 0) {
        e.preventDefault();
        chooseAtRow(atRows[Math.max(0, Math.min(atIndex, atRows.length - 1))]);
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        setAtOpen(false);
        return;
      }
    }

    const ta = textareaRef.current;
    const direction = ta && promptHistoryDirection(e, ta.value, ta.selectionStart, ta.selectionEnd);
    if (direction) {
      if (promptHistoryReading.current) { e.preventDefault(); return; }
      const candidates = messagesRef.current.filter(message => message.role === 'user' && !message.retainedHistory
        && (message.archiveKey || displayImageMarkers(message.parts.filter(part => part.kind === 'text')
          .map(part => part.text).join('\n'), message.images).trim()));
      const scope = `${activeIdRef.current ?? ''}/${sessionGenerationRef.current}`;
      const step = promptHistoryRef.current.move(scope, candidates, ta.value, direction);
      if (step) {
        e.preventDefault();
        void recallPrompt(step, scope, ta.value, direction);
        return;
      }
    }

    if (shouldSendComposerOnEnter(e, coarsePointer)) {
      e.preventDefault();
      sendMessage();
    }
  }

  async function recallPrompt(step: { entry: Message } | { text: string }, scope: string, draft: string, direction: -1 | 1) {
    const revision = promptHistoryRevision.current;
    const release = 'entry' in step ? holdTimelineMessages([step.entry]) : () => {};
    promptHistoryReading.current = true;
    try {
      const message = 'entry' in step ? await readTimelineMessage(step.entry) : null;
      const text = message ? displayImageMarkers(message.parts.filter(part => part.kind === 'text')
        .map(part => part.text).join('\n'), message.images) : ('text' in step ? step.text : '');
      const ta = textareaRef.current;
      if (!ta || composingRef.current || revision !== promptHistoryRevision.current || ta.value !== draft
        || scope !== `${activeIdRef.current ?? ''}/${sessionGenerationRef.current}`) return;
      if ('entry' in step) promptHistoryRef.current.accept(text);
      setInput(text);
      setSlashOpen(false);
      setAtOpen(false);
      requestAnimationFrame(() => {
        if (ta.value !== text || revision !== promptHistoryRevision.current
          || scope !== `${activeIdRef.current ?? ''}/${sessionGenerationRef.current}`) return;
        // Stay at the appropriate boundary so repeated arrows can keep browsing.
        const position = direction < 0 && text.includes('\n') ? 0 : text.length;
        ta.setSelectionRange(position, position);
        ta.style.height = 'auto';
        ta.style.height = Math.min(ta.scrollHeight, 160) + 'px';
      });
    } catch {
      // Never recall an archive preview as if it were the person's full prompt.
      promptHistoryRef.current.reset();
    } finally {
      release();
      promptHistoryReading.current = false;
    }
  }

  async function handleStop() {
    const stopGeneration = sessionGenerationRef.current;
    const recoveryNeedsStop = chatRecoveryPolicy(chatRecoveryRef.current).allowStop;
    const requestAlias = !sync || recoveryNeedsStop ? requestIdRef.current : null;
    const stillCurrent = () => stopGeneration === sessionGenerationRef.current
      && (requestAlias === null || requestIdRef.current === requestAlias);
    try {
      if (!sync && compactCommandRef.current && activeIdRef.current) {
        // `/command` answers that it was stopped, which releases the composer.
        await stopChat(activeIdRef.current);
      } else if (requestAlias) {
        const detached = abortRef.current === null;
        const stopSession = activeIdRef.current;
        await stopChat(requestAlias);
        if (detached && stillCurrent()) {
          // Stop acknowledges cancellation, which may precede registry cleanup.
          let active = false;
          if (stopSession) {
            try {
              active = (await getActiveChatSessions()).includes(stopSession);
            } catch {
              if (stillCurrent()) pushCommandNotice(t('chat.detachedStopUnconfirmed'));
              return;
            }
          }
          if (!stillCurrent()) return;
          if (active) {
            pushCommandNotice(t('chat.detachedStopping'));
            return;
          }
          transitionChatRecovery({ type: 'stop_succeeded' });
          requestIdRef.current = null;
          if (!sync) setBusy(false);
          setQueued([]);
          onPermissionResolved?.(null);
          pushCommandNotice(t('chat.detachedStopped'));
        }
      } else if (sync) {
        // Named, so the daemon stops **this** session's turn: with more than one
        // session live, stopping "the current one" would cancel another
        // window's work.
        //
        // The session is the one the **live stream** belongs to, not the one
        // the canvas shows: a person can be reading another session's history
        // while a turn runs here, and stopping the one they are reading would
        // leave the running turn alone.
        //
        // So there is no fallback: the live stream's own session is the only
        // one that can be named. `activeIdRef` follows the canvas, and the
        // canvas may be showing another session's history entirely.
        //
        // The button is only on screen when there is a session to name (see
        // `canStop`), so this is the one case that cannot happen — and if it
        // somehow does, the daemon is told rather than the turn left running.
        const stopId = liveSessionIdRef.current;
        if (!stopId) {
          pushCommandNotice(t('chat.sessionUnknownToStop'));
          return;
        }
        await postLiveStop(stopId);
      }
    } catch (error) {
      if (!stillCurrent()) return;
      returnQueued();
      pushReplyNotice(t('chat.cancelFailed', { error: String(error) }), 'error');
      if (!sync) {
        // Keep an attached stream alive so a later authoritative terminal can
        // still recover it. A detached stream has no reattach path, so it stays
        // explicitly locked with its stop alias available for retry.
        transitionChatRecovery({ type: 'stop_failed' });
        if (abortRef.current === null) setBusy(false);
      }
    }
  }

  /** The arrow keys can move past the edge of a scrolling menu. */
  function keepInView(menu: { current: HTMLElement | null }) {
    requestAnimationFrame(() => menu.current?.querySelector('.active:not([role="tab"])')?.scrollIntoView({ block: 'nearest' }));
  }
  function pickSlashItem(item: SlashMenuItem) {
    if (!item.page) return insertSkill(item.name);
    // The page opens over the draft, which only loses the command itself.
    const ta = textareaRef.current;
    const pos = ta?.selectionStart ?? input.length;
    const range = detectSlashMenuQuery(ta?.value ?? input, pos);
    if (range) setInput(input.slice(0, range.start) + input.slice(pos), range.start);
    setSlashOpen(false);
    onOpenPage(item.page);
  }
  // 从光标前的 / 替换为选中的技能名。
  function insertSkill(name: string) {
    const ta = textareaRef.current;
    if (!ta) return;
    const pos = ta.selectionStart ?? ta.value.length;
    const before = ta.value.slice(0, pos);
    const after = ta.value.slice(pos);
    const range = detectSlashMenuQuery(ta.value, pos);
    if (!range) return;
    const plugin = pluginCommands.find(c => c.name === name);
    selectedPlugin.current = sessionId && plugin && !slashCommandMap.has(name) && !slashSkills?.some(s => s.name === name)
      ? {session: sessionId, sync, generation: sessionGenerationRef.current, command: plugin} : null;
    const slashIdx = range.start;
    const next = before.slice(0, slashIdx) + `/${name} ` + after;
    setInput(next, slashIdx + name.length + 2);
    setSlashOpen(false);
    // Commit this explicit selection immediately. A deferred caret callback can
    // otherwise overwrite a subsequent select-all/paste and append a second skill.
    ta.value = next;
    ta.focus();
    const newPos = slashIdx + name.length + 2;
    ta.setSelectionRange(newPos, newPos);
    ta.style.height = 'auto';
    ta.style.height = Math.min(ta.scrollHeight, 160) + 'px';
  }

  // 把当前 @ 段替换为相对路径 rel，不自动追加空格，目录可继续下钻补全。
  function setAtMention(rel: string, isDir: boolean) {
    const ta = textareaRef.current;
    if (!ta) return;
    const pos = ta.selectionStart ?? ta.value.length;
    const range = detectAtMentionRange(ta.value, pos);
    if (!range) return;
    const next = applyAtMentionSelection(ta.value, range, rel, isDir);
    setInput(next.text, next.cursor);
    setAtOpen(next.keepOpen);
    setAtQuery(next.query);
    if (next.keepOpen) { setAtItems([]); setAtSearchItems([]); setAtSearchFor(null); }
    setAtIndex(0);
    requestAnimationFrame(() => {
      ta.focus();
      ta.setSelectionRange(next.cursor, next.cursor);
      ta.style.height = 'auto';
      ta.style.height = Math.min(ta.scrollHeight, 160) + 'px';
    });
  }

  // 选择 @ 菜单某一行：「..」返回上级；搜索结果整体插入其完整相对路径（`full`）；
  // 下钻行则拼上当前目录段。目录插入后保留 `/` 可继续下钻。
  function chooseAtRow(row: { name: string; is_dir: boolean; up?: boolean; full?: string; session?: SessionMetaWithProject }) {
    if (row.session) {
      const ta = textareaRef.current;
      if (!ta) return;
      const range = detectAtMentionRange(ta.value, ta.selectionStart ?? ta.value.length);
      if (!range) return;
      const token = sessionReferenceToken(row.session) + ' ';
      const next = ta.value.slice(0, range.start) + token + ta.value.slice(range.end);
      setInput(next, range.start + token.length);
      setAtOpen(false);
      requestAnimationFrame(() => { ta.focus(); ta.setSelectionRange(range.start + token.length, range.start + token.length); });
      return;
    }
    if (row.up) {
      const trimmed = atDirPart.replace(/\/+$/, '');
      const idx = trimmed.lastIndexOf('/');
      const parent = idx >= 0 ? trimmed.slice(0, idx + 1) : '';
      const ta = textareaRef.current;
      if (!ta) return;
      const range = detectAtMentionRange(ta.value, ta.selectionStart ?? ta.value.length);
      if (!range) return;
      const nextText = ta.value.slice(0, range.start) + `@${parent}` + ta.value.slice(range.end);
      setInput(nextText, range.start + 1 + parent.length);
      setAtQuery(parent);
      setAtIndex(0);
      requestAnimationFrame(() => {
        ta.focus();
        const cursor = range.start + 1 + parent.length;
        ta.setSelectionRange(cursor, cursor);
      });
    } else if (row.full !== undefined) {
      // Search hit: `full` is already the complete cwd-relative path (dirs end
      // with `/`), so insert it verbatim — don't re-prefix with atDirPart.
      setAtMention(row.full, row.is_dir);
    } else {
      setAtMention(atDirPart + row.name + (row.is_dir ? '/' : ''), row.is_dir);
    }
  }

  // Auto-resize textarea + slash-command + @-mention detection. Runs on every
  // input event (composition drafts included) so state always mirrors the DOM;
  // Preact's equal-value check then never writes the pre-edit buffer back.
  function commitComposerInput(ta: HTMLTextAreaElement) {
    promptHistoryRef.current.reset();
    promptHistoryRevision.current++;
    const val = ta.value;
    if (selectedPlugin.current && parseSlashCommand(val)?.name !== selectedPlugin.current.command.name)
      selectedPlugin.current = null;
    setInput(val, ta.selectionEnd);
    ta.style.height = 'auto';
    ta.style.height = Math.min(ta.scrollHeight, 160) + 'px';

    const pos = ta.selectionStart ?? val.length;

    const slashRange = detectSlashMenuQuery(val, pos);
    if (slashRange) {
      setAtOpen(false);
      setSlashQuery(slashRange.query);
      setSlashIndex(0);
      setSlashOpen(true);
      setSlashSkillsOnly(slashRange.skillsOnly);
      return;
    }

    // 检测光标前是否有 @（行首 或 空格后）。@ 后文本可含 "/" 以进入子目录；
    // 实际列目录/过滤由派生的 atTargetDir + useEffect 处理（见上）。
    const atRange = detectAtMentionRange(val, pos);
    if (atRange) {
      const query = atRange.token;
      if (query.length <= 120) {
        setSlashOpen(false);
        setAtQuery(query);
        setAtIndex(0);
        if (!atOpen) setAtKind('files');
        setAtOpen(true);
        return;
      }
    }

    setSlashOpen(false);
    setAtOpen(false);
  }

  function handleInput(e: Event) {
    const ta = e.target as HTMLTextAreaElement;
    // 始终把 DOM 值镜像进 state（包括组合期的中间草稿）。textarea 保持受控
    // (value={input})，而 Preact 只在 state 与 DOM 值不同时才写回，因此：
    //   - 组合期 state 永远等于 DOM，写回不会发生，IME 预编辑缓冲不受干扰；
    //   - 无关 re-render 也不会把陈旧值写回（旧的 `value={composing ? undefined
    //     : input}` 失控 hack 会在 compositionend 读到尚未提交进 ta.value 的
    //     旧值，随后受控渲染把它强写回，刚选中的中文整段被抹掉——即"再输入
    //     会覆盖原文"的 bug）。
    commitComposerInput(ta);
  }

  function handleCompositionStart() {
    composingRef.current = true;
  }

  function handleCompositionEnd() {
    composingRef.current = false;
    // 不在此处提交值：compositionend 之后浏览器必定补发一次 input 事件
    // （inputType=insertCompositionText，携带最终值），由 handleInput 同步。
    // 在 compositionend 直接读 ta.value 在 WebKit 下可能还是预编辑旧值。
  }

  // 在 textarea 光标处插入文本（skill 命令 / 文件路径），并复位高度、聚焦。
  // 若 `replaceSkill` 为 true，先清空输入框再插入，避免反复选择技能时累加。
  function insertAtCursor(text: string, replaceSkill = false) {
    const ta = textareaRef.current;
    if (replaceSkill) {
      setInput(text, text.length);
    } else if (!ta) {
      setInput((v) => v + text);
    } else {
      const start = ta.selectionStart ?? ta.value.length;
      const end = ta.selectionEnd ?? ta.value.length;
      setInput(ta.value.slice(0, start) + text + ta.value.slice(end), start + text.length);
    }
    requestAnimationFrame(() => {
      const el = textareaRef.current;
      if (!el) return;
      el.focus();
      const pos = replaceSkill ? text.length : (ta?.selectionStart ?? el.value.length) + text.length;
      el.setSelectionRange(pos, pos);
      el.style.height = 'auto';
      el.style.height = Math.min(el.scrollHeight, 160) + 'px';
    });
  }

  // 文件选择器选中 → 插入绝对路径（前面光标非空白则补一个空格，末尾留空格）。
  function handlePickFile(path: string) {
    const ta = textareaRef.current;
    const start = ta?.selectionStart ?? input.length;
    const before = (ta?.value ?? input).slice(0, start);
    const needLead = before.length > 0 && !/\s$/.test(before);
    insertAtCursor((needLead ? ' ' : '') + path + ' ');
  }

  // 其它应用「分享到 AtomCode」进入的内容。
  //
  // 宿主先把 `content://` 拷成 cache 里的真实路径（shell / git / read_file 都只认路径），
  // 这里取走并插进输入框——与上面文件选择器产出的形态完全一致，模型看到的都是路径。
  // 两处都要取：首次挂载可能是分享直接启动了进程，之后新增的分享靠宿主派发的事件。
  useEffect(() => {
    const collect = () => {
      const shared = takeShares();
      if (!shared) return;
      const parts = [...shared.paths, shared.text]
        .map((part) => part.trim())
        .filter(Boolean);
      if (parts.length === 0) return;
      insertAtCursor(parts.join(' ') + ' ');
    };
    collect();
    window.addEventListener('atomcode:share', collect);
    return () => window.removeEventListener('atomcode:share', collect);
    // 只在挂载时装一次：insertAtCursor 读的是 ref 与 setState，事件处理里用同一份即可。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 语音输入：识别结果是宿主异步送回来的。
  //
  // 与分享同一套形状——字段可读，读一次就清，所以挂载时和事件到来时都取一遍；识别器
  // 取消或什么都没听懂时宿主不写字段，这里自然什么也不插。
  useEffect(() => {
    const collect = () => {
      const heard = takeVoiceText().trim();
      if (!heard) return;
      insertAtCursor(heard + ' ');
    };
    collect();
    window.addEventListener('atomcode:voice', collect);
    return () => window.removeEventListener('atomcode:voice', collect);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 语音输入的三条路径：系统识别器 → 本地转写插件 → 模型 API。
  //
  // 顺序按代价排：系统识别器最省（不要权限、不要联网、不要装东西），本地插件次之
  // （私密且免费），模型 API 最后（能用，但花一次请求，音频也离开设备）。宿主说没有
  // 识别器时才往下走；那两项能力只有 daemon 看得见，所以点下去先问它一次再决定说什么。
  const [voicePhase, setVoicePhase] = useState<'idle' | 'recording' | 'transcribing'>('idle');
  const [voiceChoices, setVoiceChoices] = useState<VoiceCapabilities | null>(null);

  async function handleVoiceClick() {
    // 录第二下是「结束」，不是「重新开始」：一句话有多长没人预先知道。
    if (voicePhase === 'recording') {
      void finishVoiceRecording();
      return;
    }
    if (voicePhase !== 'idle') return;
    // 1) 系统识别器：结果通过 atomcode:voice 事件异步回来，这里不等。
    if (startVoiceInput()) return;
    // 2) 没有识别器：问 daemon 能降级到什么，再让用户挑。
    try {
      setVoiceChoices(await voiceCapabilities());
    } catch (error) {
      pushCommandNotice(
        t('chat.voiceFailed', { error: error instanceof Error ? error.message : String(error) }),
      );
    }
  }

  function beginVoiceRecording() {
    setVoiceChoices(null);
    const started = startVoiceRecording();
    if (!started.ok) {
      // permission 不是失败：宿主刚弹了系统对话框，再点一次就好。
      pushCommandNotice(
        started.reason === 'permission'
          ? t('chat.voiceNeedsPermission')
          : t('chat.voiceFailed', { error: started.reason ?? 'unknown' }),
      );
      return;
    }
    setVoicePhase('recording');
  }

  async function finishVoiceRecording() {
    const path = stopVoiceRecording();
    if (!path) {
      setVoicePhase('idle');
      pushCommandNotice(t('chat.voiceEmpty'));
      return;
    }
    setVoicePhase('transcribing');
    try {
      const transcript = await transcribeRecording(path);
      insertAtCursor(transcript.text + ' ');
    } catch (error) {
      pushCommandNotice(
        t('chat.voiceFailed', { error: error instanceof Error ? error.message : String(error) }),
      );
    } finally {
      // The take has served its purpose either way. Leaving it in the app's
      // cache would keep raw microphone audio around indefinitely for a
      // transcript that already exists — so it goes now, not "later".
      discardVoiceRecording();
      setVoicePhase('idle');
    }
  }

  // 追加图片（上传或粘贴）：压缩到长边 1568px 后入列，限制总数。
  //
  // 以前这里按 2MB 直接拒绝——手机上拍照的图通常 3–8MB，等于附件功能在
  // Android 上永远用不了。现在浏览器先做一次降采样（与 daemon 的
  // image_normalize 同一长边上限），只有连解码都不该尝试的超大文件才拒绝。
  async function addImageFiles(files: File[] | FileList) {
    const offered = Array.from(files);
    if (offered.length === 0) return;
    const arr = offered.filter((f) => f.type.startsWith('image/') && f.size > 0);
    if (arr.length === 0) {
      // The picker handed us something we cannot read (an empty file from a camera
      // that failed to write, or a type we do not accept). Saying so is the point:
      // silently doing nothing looks like the attachment button is broken.
      setAttachError(t('attach.unreadable'));
      return;
    }
    const oversized = arr.filter((f) => f.size > MAX_RAW_BYTES);
    const candidates = arr.filter((f) => f.size <= MAX_RAW_BYTES);
    const generation = sessionGenerationRef.current;
    const parsed = await Promise.all(candidates.map(fileToImageData));
    const images = parsed.filter((x): x is ImageData => x !== null);
    const unreadable = parsed.length - images.length;
    if (oversized.length > 0) {
      setAttachError(t('attach.tooLarge', { mb: String(MAX_RAW_MB) }));
    } else if (unreadable > 0) {
      setAttachError(t('attach.unreadable'));
    } else {
      setAttachError(null);
    }
    if (images.length === 0) return;
    // 解析期间切换了会话就丢弃：这些附件属于发起时的会话。
    if (sessionGenerationRef.current !== generation || renderedSessionIdRef.current !== sessionId) return;
    const added = draftAttachments(images, sessionId);
    setAttachments(prev => [...prev, ...added].slice(0, MAX_IMAGES));
  }

  function removePendingImage(idx: number) {
    setAttachments(prev => prev.filter((_, i) => i !== idx));
  }

  // 粘贴图片：从剪贴板提取图片文件（有图才拦截默认行为，纯文本粘贴不受影响）。
  function handlePaste(e: ClipboardEvent) {
    const items = e.clipboardData?.items;
    if (!items) return;
    const files: File[] = [];
    for (const it of Array.from(items)) {
      if (it.kind === 'file' && it.type.startsWith('image/')) {
        const f = it.getAsFile();
        if (f) files.push(f);
      }
    }
    if (files.length) {
      e.preventDefault();
      addImageFiles(files);
    }
  }

  // A file dropped anywhere on the page: without this the browser leaves for the
  // file itself and takes the conversation view with it. Images go to the draft.
  const [dropping, setDropping] = useState(false);
  const dropImages = useRef(addImageFiles);
  dropImages.current = addImageFiles;
  const acceptsDrop = !browseSession;
  useEffect(() => {
    const files = (event: DragEvent) => !event.defaultPrevented && event.dataTransfer?.types.includes('Files');
    const over = (event: DragEvent) => {
      if (!files(event)) return;
      event.preventDefault();
      event.dataTransfer!.dropEffect = acceptsDrop ? 'copy' : 'none';
      setDropping(acceptsDrop);
    };
    const leave = (event: DragEvent) => { if (!event.relatedTarget) setDropping(false); };
    const drop = (event: DragEvent) => {
      setDropping(false);
      if (!files(event)) return;
      event.preventDefault();
      if (acceptsDrop) void dropImages.current(event.dataTransfer!.files);
    };
    window.addEventListener('dragover', over);
    window.addEventListener('dragleave', leave);
    window.addEventListener('drop', drop);
    return () => {
      window.removeEventListener('dragover', over);
      window.removeEventListener('dragleave', leave);
      window.removeEventListener('drop', drop);
    };
  }, [acceptsDrop]);

  const lastIdx = messages.length - 1;

  // 会话内搜索: Cmd/Ctrl+F 呼出浮动搜索框,Esc/× 关闭;输入关键词改变字符背景并高亮,
  // Enter/Shift+Enter(或 ↑/↓)在匹配消息间跳转并滚动定位(反查定位)。关闭态
  // 完全不占布局空间,不挤压消息区。仅前端,不动后端。
  const [search, setSearch] = useState('');
  const [searchOpen, setSearchOpen] = useState(false);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const searchTrim = search.trim().toLowerCase();
  // 不过滤时间线，而是展示完整消息流
  const liveFrom = historyDisplay.active ? historyDisplay.liveStart : 0;
  const processes = turnProcesses(messages, busy);
  const viewOf = (process: TurnProcess) => searchTrim || !hasProcessRow(process) ? 'all'
    : processView(process, processChoice(`${activeIdRef.current ?? sessionId}/${process.key}`));
  const pageAt = (start: number | null) => groupedTimelinePage(messages, limits.mounted, start, limits.pageBytes,
    processes, viewOf, isCard, rowsInView(limits.mounted, window.innerHeight));
  const timeline = pageAt(timelineStart);
  const range = timeline.range;
  const page = useTimelinePage(messages,
    historyDisplay.showLive ? timeline.indexes.filter(index => index >= liveFrom) : [], readTimelineMessage,
    `${sessionId}/${sessionGenerationRef.current}`);
  const visibleMessages = page.items.filter((item): item is { msg: Message; origIdx: number } => item.msg !== undefined);
  /** The message at one end of the view, which has to stay where it is. */
  function rowInView(viewport: HTMLElement, first: boolean) {
    const line = viewport.getBoundingClientRect().top;
    const rows = page.items.map(item => ({ index: item.origIdx, box: matchRefs.current[item.origIdx]?.isConnected
      ? matchRefs.current[item.origIdx]!.getBoundingClientRect() : undefined }))
      .filter(row => row.box && row.box.bottom > line && row.box.top < line + viewport.clientHeight);
    const row = first ? rows[0] : rows[rows.length - 1];
    return row && { index: row.index, top: row.box!.top };
  }
  function showTimelinePage(start: number | null, preserve = false) {
    if (historyDisplay.active) {
      setHistoryTarget(null); setHistoryReset(value => value + 1);
      setHistoryDisplay({ active: false, showLive: true, liveStart: 0 });
    }
    releaseNavigationFollow();
    const viewport = scrollRef.current;
    const before = start !== null && start < range.start;
    if (preserve && viewport) {
      const row = rowInView(viewport, before);
      if (row) timelineAnchorRef.current = { ...row, start, before };
    } else timelineAnchorRef.current = null;
    timelineIgnoreScrollRef.current = performance.now() + 500;
    setTimelineStart(start);
    if (!preserve) requestAnimationFrame(() => { if (scrollRef.current) scrollRef.current.scrollTop = 0; });
  }
  useLayoutEffect(() => {
    const anchor = timelineAnchorRef.current;
    const viewport = scrollRef.current;
    if (!anchor || page.loading || anchor.start !== timelineStart || !viewport) return;
    const node = matchRefs.current[anchor.index];
    viewport.scrollTop = node?.isConnected ? viewport.scrollTop + node.getBoundingClientRect().top - anchor.top
      : anchor.before ? Math.max(0, viewport.scrollHeight - viewport.clientHeight) : 0;
    timelineScrollRef.current = timelinePlacedRef.current = viewport.scrollTop;
    timelineIgnoreScrollRef.current = performance.now() + 500;
    timelineAnchorRef.current = null;
  }, [range.start, range.end, timelineStart, page.loading]);
  // The arrow is for what is below. Over the end of the conversation it led nowhere.
  moreBelow.current = () => {
    const el = scrollRef.current;
    return range.end < messages.length || (historyDisplay.active && !historyDisplay.showLive)
      || !el || el.scrollHeight - el.scrollTop - el.clientHeight > BOTTOM_SLACK;
  };
  useEffect(() => {
    if (!atBottomRef.current) setShowJumpBtn(moreBelow.current());
  }, [messages, tokens, queued.length, range.start, range.end, page.loading, processExpanded, processDetail, historyDisplay]);
  async function loadServerHistory(retry = false) {
    const id = activeIdRef.current;
    const cursor = serverHistory.cursor;
    const project = activeSession?.project_hash;
    if (!id || id !== serverHistory.session || !cursor || !project || serverHistoryRequest.current
      || (!retry && serverHistoryError?.session === id)) return;
    setServerHistoryError(null);
    const generation = sessionGenerationRef.current;
    const controller = new AbortController();
    serverHistoryRequest.current = controller;
    setServerHistoryLoading(true);
    try {
      const detail = await getSessionPage(project, id, controller.signal, cursor);
      if (controller.signal.aborted || generation !== sessionGenerationRef.current || activeIdRef.current !== id) return;
      const older = segmentMessages(sessionMessagesToDisplay(detail.messages, false));
      const viewport = scrollRef.current;
      const row = viewport && rowInView(viewport, true);
      if (row) timelineAnchorRef.current = { index: row.index + older.length, top: row.top,
        start: older.length + timeline.windowStart, before: true };
      atBottomRef.current = false;
      setTimelineStart(older.length + timeline.windowStart);
      setMessages(current => [...older, ...current]);
      setServerHistory({ session: id, cursor: detail.history_older, baseline: serverHistoryRef.current.baseline });
    } catch (error) {
      if (!controller.signal.aborted && generation === sessionGenerationRef.current && activeIdRef.current === id) {
        setServerHistoryError({ session: id, expired: error instanceof ApiCallError && error.status === 409 });
      }
    } finally {
      if (serverHistoryRequest.current === controller) {
        serverHistoryRequest.current = null;
        setServerHistoryLoading(false);
      }
    }
  }
  function pageTimeline(direction: number) {
    if (page.loading || (historyDisplay.active && !historyDisplay.showLive) || performance.now() < timelineIgnoreScrollRef.current) return;
    const viewport = scrollRef.current;
    if (!viewport) return;
    if (direction > 0 && !atBottomRef.current && !moreBelow.current()) {
      // At the end already, so nothing scrolls to say that the reader came back.
      navScrollIntent.current.interact();
      recomputeAtBottom();
    } else if (direction < 0 && viewport.scrollTop <= 80 && range.start > liveFrom) {
      // Half a window on from the edge: the page itself may be far longer than one.
      const edge = { start: range.start, end: Math.min(range.end, range.start + limits.mounted) };
      showTimelinePage(adjacentTimelineStart(messages, edge, -1, limits.mounted, limits.pageBytes, liveFrom), true);
    } else if (direction < 0 && viewport.scrollTop <= 80 && range.start === 0) {
      void loadServerHistory();
    } else if (direction > 0 && viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight <= 80 && range.end < messages.length) {
      const edge = { start: Math.max(timeline.windowStart, range.end - limits.mounted), end: range.end };
      let next = adjacentTimelineStart(messages, edge, 1, limits.mounted, limits.pageBytes);
      const candidate = pageAt(next);
      // An overlap inside the same collapsed group cannot advance the page.
      if (candidate.range.end <= range.end && candidate.range.start <= range.start) next = range.end;
      showTimelinePage(next, true);
    }
  }
  function onTimelineScroll() {
    const top = scrollRef.current?.scrollTop ?? 0;
    const direction = top - timelineScrollRef.current;
    timelineScrollRef.current = top;
    recomputeAtBottom(); updateActiveTurn();
    // Native clamping, anchoring and restoration also emit scroll events.
    // Only an active scrollbar drag may turn those events into pagination.
    if (direction && timelineScrollbarDragRef.current) pageTimeline(direction);
  }
  async function copyAssistantTurn(index: number): Promise<string> {
    const snapshot = messagesRef.current;
    const { start, end } = assistantTurnRange(snapshot, index);
    const parts: string[] = [];
    const release = holdTimelineMessages(snapshot.slice(start, end));
    try {
      for (let i = start; i < end; i++) {
        if (snapshot[i].role !== 'assistant') continue;
        const full = await readTimelineMessage(snapshot[i]);
        const text = messageFullText(full, t);
        if (text) parts.push(text);
      }
      return parts.join('\n\n');
    } finally { release(); }
  }
  const pollGroups = useMemo(() => groupEmptyPolls(searchTrim ? [] : visibleMessages.map(({ msg }) => msg)), [visibleMessages, searchTrim]);
  const toolRuns = useMemo(() => {
    if (searchTrim) return NO_RUNS;
    const cuts = new Set<number>();
    visibleMessages.forEach(({ origIdx }, index) => {
      if (origIdx !== (index ? visibleMessages[index - 1].origIdx + 1 : 0)) cuts.add(index);
    });
    const end = visibleMessages[visibleMessages.length - 1];
    if (end && end.origIdx !== messages.length - 1) cuts.add(visibleMessages.length);
    return groupToolRuns(visibleMessages.map(({ msg }) => msg), tool => skippedStep(tool, pollGroups), cuts);
  }, [visibleMessages, messages.length, searchTrim, pollGroups]);
  const turnWebSources = useMemo(() => webSourcesByTurnEnd(messages), [messages]);
  // 计算匹配的原始消息索引列表
  const timelineSearch = useTimelineSearch(messages, searchTrim, searchOpen,
    `${activeSession?.project_hash ?? ''}/${sessionId ?? ''}`, readTimelineMessage, messageText, holdTimelineMessages);
  const matchPositions = timelineSearch.matches;

  const matchRefs = useRef<Record<number, HTMLElement | null>>({});
  const navigationScope = `${activeSession?.project_hash ?? ''}/${sessionId ?? ''}`;
  // Share the rail's existing transcript read, including after undo or resume.
  const [recorded, setRecorded] = useState<{ scope: string; turns: TranscriptTurn[] }>();
  const fileChanges = useMemo(() => filesByAssistantIndex(messages,
    recorded?.scope === navigationScope ? recorded.turns : []), [messages, recorded, navigationScope]);
  // Live and resumed messages carry provider call IDs. The daemon can resolve
  // one unambiguous ID back to the exact journal turn, including after compaction.
  const turnTailAnchors = useMemo(() => {
    const anchors = new Map<number,string>();
    let call: string | undefined;
    const joined = joinedMessages(messages);
    for (const [i,message] of messages.entries()) {
      if (message.role === 'user' && !joined.has(i)) call = undefined;
      for (const part of message.parts) if (part.kind === 'tool') call = part.tool.id;
      if (call && message.role === 'assistant') anchors.set(i,call);
    }
    return anchors;
  },[messages]);
  const navTurns = useMemo(() => deriveTurnNavigation(messages,
    new Set(pendingSteers.filter(steer => steer.confirmed).map(steer => steer.id))), [messages, pendingSteers]);
  function updateActiveTurn() {
    const el = scrollRef.current;
    if (!el || page.loading || navTurns.length === 0) return;
    // At the end of the live timeline, short replies may leave several older
    // turns above the latest one. The bottom means the latest turn, regardless
    // of which older prompt happens to intersect the top reading line.
    if ((!historyDisplay.active || historyDisplay.showLive) && range.end === messages.length
      && el.scrollHeight - el.scrollTop - el.clientHeight <= BOTTOM_SLACK) {
      setActiveNavIndex(navTurns.length - 1);
      return;
    }
    const readingLine = el.getBoundingClientRect().top + 48;
    // Offscreen user anchors are intentionally unmounted. Only measure the
    // bounded visible slice; Infinity placeholders are not a sorted DOM index.
    const spans: { index: number; bottom: number }[] = [];
    const start = Math.max(0, navTurns.findIndex(turn => turn.endIndex >= range.start));
    for (let i = start; i < navTurns.length && navTurns[i].messageIndex < range.end; i++) {
      const turn = navTurns[i];
      let bottom: number | undefined;
      for (let j = Math.max(range.start, turn.messageIndex); j <= Math.min(range.end - 1, turn.endIndex); j++) {
        const node = matchRefs.current[j];
        if (node?.isConnected) bottom = Math.max(bottom ?? -Infinity, node.getBoundingClientRect().bottom);
      }
      if (bottom !== undefined) spans.push({ index: i, bottom });
    }
    const index = turnAtReadingSpan(spans, readingLine);
    if (index !== null) setActiveNavIndex(previous => previous === index ? previous : index);
  }
  function interactWithTimeline(event: Event) {
    processReadIntent.current = true;
    timelinePlacedRef.current = null;
    if (timelineStart === null && !atBottomRef.current) setTimelineStart(timeline.windowStart);
    if (event.type === 'pointerdown') {
      timelineScrollbarDragRef.current = event.target === scrollRef.current
        && (event as PointerEvent).pointerType === 'mouse';
    }
    if (event.type === 'keydown') {
      const key = event as KeyboardEvent;
      const editing = (key.target as Element | null)?.closest('input, textarea, select, [contenteditable="true"]');
      if (!editing && !key.ctrlKey && !key.metaKey && !key.altKey) {
        if (['ArrowUp', 'PageUp', 'Home'].includes(key.key)) pageTimeline(-1);
        if (['ArrowDown', 'PageDown', 'End'].includes(key.key)) pageTimeline(1);
      }
    }
    if (event.type === 'wheel') pageTimeline((event as WheelEvent).deltaY);
    if (event.type === 'touchstart') timelineTouchRef.current = (event as TouchEvent).touches[0]?.clientY ?? null;
    if (event.type === 'touchmove') {
      const y = (event as TouchEvent).touches[0]?.clientY;
      if (y != null && timelineTouchRef.current != null) pageTimeline(timelineTouchRef.current - y);
      timelineTouchRef.current = y ?? null;
    }
    navScrollIntent.current.interact();
    scrollRestorationRef.current?.interact();
    // Reading older messages must not close the inline history window.
  }
  function releaseNavigationFollow() {
    timelinePlacedRef.current = null;
    navScrollIntent.current.interact();
    scrollRestorationRef.current?.interact();
    atBottomRef.current = false;
    setShowJumpBtn(moreBelow.current());
  }
  function navigateNode(node: HTMLElement) {
    timelineIgnoreScrollRef.current = performance.now() + 800;
    const viewport = scrollRef.current;
    if (!viewport) return;
    releaseNavigationFollow();
    const top = viewport.scrollTop + node.getBoundingClientRect().top - viewport.getBoundingClientRect().top - 20;
    const target = Math.max(0, Math.min(top, viewport.scrollHeight - viewport.clientHeight));
    navScrollIntent.current.jumpTo(target);
    viewport.scrollTo({ top: target,
      behavior: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth' });
  }
  function navigateTurn(messageIndex: number) {
    // Resetting the live window can itself scroll before its anchor is mounted.
    // Archive paging must ignore both this reflow and the subsequent smooth jump.
    timelineIgnoreScrollRef.current = performance.now() + 800;
    const generation = sessionGenerationRef.current;
    setTimelineStart(targetTimelineStart(messages, messageIndex, limits.mounted, limits.pageBytes));
    setHistoryTarget(null); setHistoryReset(value => value + 1);
    setHistoryDisplay({ active: false, showLive: true, liveStart: 0 });
    // Let the archived window reset before measuring the current message.
    requestAnimationFrame(() => {
      const node = matchRefs.current[messageIndex];
      if (generation === sessionGenerationRef.current && node?.isConnected) navigateNode(node);
    });
    setNavHighlight(messageIndex);
    if (navFlashTimer.current) clearTimeout(navFlashTimer.current);
    navFlashTimer.current = setTimeout(() => setNavHighlight(null), 1800);
  }
  function navigateHistoricalTurn(record: TranscriptTurn) {
    releaseNavigationFollow(); setActiveHistoryTurn(record.turn_id);
    navScrollIntent.current.jumpTo(Infinity); // Hold follow while the read-only record is loading.
    setHistoryTarget(previous => ({ turnId: record.turn_id, request: (previous?.request ?? 0) + 1, scope: navigationScope }));
  }
  useEffect(() => {
    setHistoryTarget(null); setHistoryReset(value => value + 1); setHistoryDisplay({ active: false, showLive: true, liveStart: 0 });
    setTimelineStart(null); timelineAnchorRef.current = null; timelinePlacedRef.current = null; timelineScrollRef.current = 0;
    setNavHighlight(null); setActiveNavIndex(0); navScrollIntent.current.interact();
    return () => { if (navFlashTimer.current) clearTimeout(navFlashTimer.current); };
  }, [navigationScope]);
  useEffect(() => {
    // A page swap or process collapse can replace the visible turn without a
    // scroll event (especially when it fits in the viewport). Wait for hydrated
    // content and measure the new DOM instead of leaving the old rail marker.
    if (page.loading) return;
    const frame = requestAnimationFrame(updateActiveTurn);
    return () => cancelAnimationFrame(frame);
  }, [navTurns, navigationScope, range.start, range.end, page.loading, processExpanded, processDetail, searchTrim]);

  useEffect(() => {
    if (navHighlight === null || page.loading) return;
    const node = matchRefs.current[navHighlight];
    if (node?.isConnected) navigateNode(node);
  }, [navHighlight, page.loading, range.start]);

  const [matchIdx, setMatchIdxState] = useState(0);
  // P3 修复: 用 ref 镜像 matchIdx,让事件处理器在快速连击时永远读到最新值
  const matchIdxRef = useRef(0);
  const setMatchIdx = (v: number) => { matchIdxRef.current = v; setMatchIdxState(v); };
  const closeSearch = () => { setSearch(''); setMatchIdx(0); setSearchOpen(false); };
  // 搜索导航 helper: 算 newIdx → setMatchIdx → 滚动。
  const navMatch = (delta: number) => {
    const n = matchPositions.length;
    if (n === 0) return;
    const newIdx = (matchIdxRef.current + delta + n) % n;
    setMatchIdx(newIdx);
    const targetOrigIdx = matchPositions[newIdx];
    const node = matchRefs.current[targetOrigIdx];
    if (node?.isConnected) node.scrollIntoView({ behavior: 'smooth', block: 'center' });
    else navigateTurn(targetOrigIdx);
  };

  // Cmd/Ctrl+F 打开搜索并聚焦;Esc 关闭。绑定在 window 层级,焦点在输入框/按钮/
  // 消息气泡时都生效;阻止浏览器默认查找以免误触原生 UI。
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.isComposing || e.keyCode === 229) return;
      const mod = e.metaKey || e.ctrlKey;
      if (mod && e.key.toLowerCase() === 'f') {
        if (messages.length === 0) return;
        e.preventDefault();
        setSearchOpen(true);
        // 下一帧再聚焦,等 input 挂载。
        requestAnimationFrame(() => searchInputRef.current?.focus());
      } else if (e.key === 'Escape' && searchOpen) {
        e.preventDefault();
        closeSearch();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [searchOpen, messages.length]);

  // 落地态：对话为空就用 claude.ai 风格的居中落地页（无论是否已有 session id —
  // 新建会话、空的同步会话、空的历史会话都适用）。
  // Failed reads keep the retry action on screen, even if metadata says zero messages.
  const historyFailed = activeIdRef.current === sessionId && (initialHistory === 'failed' || initialHistory === 'cached');
  // Cover the render before the session-loading effect runs as well as the
  // relay's first snapshot, which may arrive well after the page has painted.
  const awaitingMetadata = !metadataUnavailable && (Boolean(restoring) || initialHistory === 'metadata');
  const awaitingConversation = awaitingMetadata || metadataUnavailable
    || (initialHistory === 'loading' && messages.length === 0)
    || (sessionId !== null && activeIdRef.current !== sessionId)
    || (sync && !liveSnapshotReady);
  // A conversation just created has nothing to wait for: it stays on this page
  // instead of flashing the other layout while its (empty) history loads.
  const justCreated = !restoring && sessionId !== null && activeSession?.id === sessionId
    && Boolean(activeSession.project_hash) && activeSession.message_count === 0;
  // Nothing to read yet: the page shows only where the conversation will be.
  const loadingConversation = messages.length === 0 && !historyHint && !historyFailed && !metadataUnavailable && awaitingConversation;
  const landing = messages.length === 0 && !historyHint && !historyFailed && (!awaitingConversation || justCreated);
  // The two layouts each mount a message box. Whoever is typing when they swap
  // keeps the caret, or every further key would go nowhere.
  const composer = textareaRef.current;
  const caret = composer && document.activeElement === composer
    ? [composer.selectionStart, composer.selectionEnd] as const : null;
  useLayoutEffect(() => {
    const next = textareaRef.current;
    if (!caret || !next || document.activeElement === next) return;
    next.focus({ preventScroll: true });
    next.setSelectionRange(caret[0], caret[1]);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [landing]);

  // 上报落地态给 App（决定是否显示会话标题头）。
  useEffect(() => {
    onLanding?.(landing);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [landing]);

  // 侧栏「技能」菜单选中 → 把 `/name ` 插入输入框（按 seq 去重，避免重复插入）。
  // replaceSkill=true 会先清除已有的技能前缀，避免反复选择时累加。
  const lastSkillSeqRef = useRef<number | null>(null);
  useEffect(() => {
    if (!skillInsert) return;
    if (lastSkillSeqRef.current === skillInsert.seq) return;
    lastSkillSeqRef.current = skillInsert.seq;
    // The skill goes in front of what was already written, in place of one
    // chosen before; the draft becomes what it is asked to do.
    const draftText = (textareaRef.current?.value ?? input).replace(/^\/[^\s/]+(?:\s+|$)/, '');
    insertAtCursor(`/${skillInsert.name} ${draftText}`, true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [skillInsert]);

  const lastComposerInsert = useRef<number | null>(null);
  useEffect(() => {
    if (!composerInsert || composerInsert.sessionId !== sessionId || lastComposerInsert.current === composerInsert.seq) return;
    lastComposerInsert.current = composerInsert.seq;
    // Keep any existing unsent text; inserting a task request never sends it.
    insertAtCursor([input, composerInsert.text].filter(value => value.trim()).join('\n\n'), true);
  }, [composerInsert, sessionId]);

  // 落地页副标题：项目名 + 缩写路径。
  const cleanCwd = cwd.replace(/\/+$/, '');
  const cwdIdx = cleanCwd.lastIndexOf('/');
  const projName = cwdIdx >= 0 ? cleanCwd.slice(cwdIdx + 1) : cleanCwd;
  const projPath =
    cleanCwd.startsWith('/Users/') || cleanCwd.startsWith('/home/')
      ? '~/' + cleanCwd.split('/').slice(3).join('/')
      : cleanCwd;

  const [patchUploading, setPatchUploading] = useState(false);
  const patchUpload = useRef<AbortController | null>(null);
  useEffect(() => {
    setPatchUploading(false);
    return () => { const upload = patchUpload.current; patchUpload.current = null; upload?.abort(); };
  }, [sessionId, browseSession?.id]);
  async function uploadPatch(file: File) {
    if (!sessionId || busyRef.current || patchUpload.current) return;
    if (file.size > 8 * 1024 * 1024) { setAttachError(t('patch.tooLarge')); return; }
    const generation = sessionGenerationRef.current;
    const controller = new AbortController(); patchUpload.current = controller;
    setPatchUploading(true); setAttachError(null);
    try {
      const reference = await importPatchFile(sessionId, file, controller.signal);
      if (!controller.signal.aborted && generation === sessionGenerationRef.current) {
        setInput(value => [value, t('patch.ready') + '\n' + reference].filter(Boolean).join('\n\n'));
        requestAnimationFrame(() => {
          const textarea = textareaRef.current;
          if (!textarea || controller.signal.aborted) return;
          textarea.style.height = 'auto';
          textarea.style.height = Math.min(textarea.scrollHeight, 160) + 'px';
          textarea.focus();
        });
      }
    } catch (error) {
      if (!controller.signal.aborted && generation === sessionGenerationRef.current) setAttachError(sessionNotConnected(error) ? t('patch.connect') : t('patch.failed', {error:String(error)}));
    } finally {
      if (patchUpload.current === controller) { patchUpload.current = null; setPatchUploading(false); }
    }
  }

  // 输入框只渲染一份，按落地/常规两处择一挂载（避免两个 textarea 抢同一 ref）。
  //
  // In sync mode the stop has to name a session: the daemon stops **that**
  // session's turn, and with more than one session live an unnamed stop would
  // stop whichever the daemon served last — another window's. So while the
  // session is still unknown, there is no stop button to press: offering one
  // that cannot say what it would stop is worse than offering none.
  const stopSessionId = liveSessionIdRef.current;
  const discovering = chatRecovery === 'checking' || chatRecovery === 'discovery_failed';
  const waitingForConnection = awaitingSession || (sync && relayWaiting) || discovering;
  const sendReady = recoveryPolicy.allowSend && !waitingForConnection;
  const canStop = (sync
    ? Boolean(stopSessionId)
    : true) &&
    (busy || (recoveryPolicy.allowStop && !discovering) || Boolean(goalProgress?.recovery) || Boolean(loopProgress?.recovery));
  // A `/compact` between turns has no turn to stop, only itself: the live
  // runtime's when sharing, this window's own `/command` otherwise.
  const canStopCompaction = !canStop && (sync
    ? Boolean(stopSessionId) && runtimeCompression !== null
    : Boolean(sessionId) && commandSince !== null);
  const canContinue = !awaitingConversation && cancelledTurn && cancelledTurn.session === sessionId
    && cancelledTurn.generation === sessionGenerationRef.current && cancelledTurn.sync === sync
    && (!sync || stopSessionId === sessionId) && !busy && !canStop && sendReady
    && !input.trim() && !attachments.length && !(sync ? liveQueue : queued).length;
  function continueTurn() {
    // A new SSE turn or a session switch may precede the next render.
    if (!canContinue || syncRef.current !== sync || busyRef.current || compactCommandRef.current || compactingRef.current || modeState.pendingMode
      || cancelledTurn.generation !== sessionGenerationRef.current || activeIdRef.current !== sessionId
      || (sync && liveSessionIdRef.current !== sessionId)) return;
    void deliver(t('chat.continuePrompt'), []);
  }
  const continueNow = !!continueSession && continueSession === sessionId && !browseSession && !awaitingConversation && sendReady && !modeState.pendingMode && (!sync || stopSessionId === sessionId);
  useEffect(() => {
    if (!continueNow) return;
    onContinued?.();
    // Opening it may have sent a message nothing was done with yet.
    if (!busyRef.current) void deliver(t('chat.continuePrompt'), []);
  }, [continueNow]);
  const goalBarSession = sync && sessionId === liveSessionIdRef.current ? sessionId : null;
  const goalControlId = goalProgress?.control_id;
  const showGoalBar = goalBarSession && goalControlId !== undefined && goalProgress?.condition?.trim()
    && (goalProgress.active || goalProgress.phase === 'paused' || goalProgress.phase === 'paused_at_cap');

  const attachmentIds = useMemo(() => sessionId ? sessionAttachmentIds(attachments, sessionId) : null, [attachments, sessionId]);
  const inputQueue = useMemo(() => queued.every(item => item.owner === sessionId && !item.images?.length)
    ? queued.map(item => ({id:'web-queue-' + item.id, role:'user' as const, source:{kind:'user' as const},
        content:[{type:'text' as const,text:item.text}]})) : null, [queued, sessionId]);
  // Native chat clears its editor when it dispatches a command. Keep the
  // submitted snapshot visible only until the user starts the next draft.
  const submitting = submissionSnapshot && submissionSnapshot.session === sessionId && submissionSnapshot.sync === sync &&
    submissionSnapshot.generation === sessionGenerationRef.current && !input && !attachments.length &&
    draft.revision === submissionSnapshot.draft.revision + (submissionSnapshot.draft.text ? 1 : 0) ? submissionSnapshot : null;
  const projectedDraft = submitting?.draft ?? draft;
  const occurrences = useMemo(() => projectedDraft.references.map(ref => {
    const clipboardText = projectedDraft.text.slice(ref.start, ref.end);
    return {occurrenceId:ref.occurrenceId, source:'reference' as const, ref:clipboardText, label:ref.label,
      appearance:'session' as const, clipboardText, offset:ref.start, length:ref.end - ref.start};
  }), [projectedDraft]);
  const selection = selectedPlugin.current;
  const claimedName = submitting?.name ?? (selection && selection.session === sessionId && selection.sync === sync &&
    selection.generation === sessionGenerationRef.current && parseSlashCommand(input)?.name === selection.command.name &&
    pluginCommands.some(command => command.instance === selection.command.instance && command.name === selection.command.name)
    ? selection.command.name : null);
  const claimAttachments = (submitting ? submitting.acceptsAttachments : selection?.command.acceptsAttachments) === true;
  const inputDock = useMemo(() => sessionId && !awaitingConversation && !historyHint && !historyFailed &&
    attachmentIds !== null && inputQueue !== null && (!pendingSteers.length || submitting) &&
    (!input || draft.owner === sessionId) && <SessionInputDock zone={{
      session:{sessionId, running:busy, blank:landing, hasMore:Boolean(serverHistory.cursor),
        historyWasPartial:Boolean(serverHistory.baseline || serverHistory.cursor), loadingOlder:serverHistoryLoading,
        historyLoadStatus:serverHistoryLoading ? 'loading' : serverHistoryError?.session === sessionId ? 'error' : 'idle',
        openState:'open', openError:null, subagent:null, removed:false,
        ...(!busy && {pendingSubmissions:[], awaitingFirstTurn:false})},
      input:{draft:projectedDraft.text, draftRev:projectedDraft.revision, phase:submitting ? (submitting.name ? 'submitting' : 'sending') : claimedName ? 'claimed' : 'plain',
        ...(claimedName && {claim:{name:claimedName, token:'/'+claimedName+' ', attachments:claimAttachments}}), attachmentIds:submitting?.attachmentIds ?? attachmentIds, occurrences, queue:inputQueue},
    }} />, [sessionId, awaitingConversation, historyHint, historyFailed, attachmentIds, inputQueue, occurrences, claimedName, claimAttachments, projectedDraft, submitting, pendingSteers.length,
      input, draft.owner, draft.revision, busy, landing, serverHistory, serverHistoryLoading, serverHistoryError]);
  const inputBox = (
    <div data-conversation-session={sessionId ?? ''} data-conversation-region="composer" class={'input-box' + (dropping ? ' is-drop-target' : '') + (messages.length > 0 ? ' can-collapse' : '') + (canStop || canStopCompaction ? ' is-running' : '') + (canContinue || (sync && liveQueue.length > 0) || pendingImages.length || previousDraft || attachError || currentTurnModel || (!sync && busy && provider !== runtimeModel?.provider) ? ' has-input-detail' : '')}>
      {sync ? (
        <QueuedCards
          items={liveQueue.map((item) => ({ id: item.client_input_id, text: item.text, images: item.images, recovered: item.recovered }))}
          draftBusy={busy || compacting || !!livePending || !!userInputReq}
          onSteer={(id) => void actOnLiveQueued(id, 'steer')}
          onRemove={(id) => void actOnLiveQueued(id, 'remove')}
        />
      ) : (
        <QueuedCards
          items={queued.map((item) => ({ id: String(item.id), text: item.text, images: item.images?.length ?? 0 }))}
          onRemove={(id) => setQueued((arr) => arr.filter((x) => String(x.id) !== id))}
        />
      )}
      {specPicker!==null&&sessionId&&createPortal(<TaskSpecifications key={sessionId} sessionId={sessionId} running={busy} initial={specPicker} onChanged={updateSpecState} onClose={()=>setSpecPicker(null)}/>,document.body)}
      {/* 宿主没有识别器才走到这里：录音交给本地插件或模型 API，而不是假装在听。 */}
      {voiceChoices && createPortal(
        <VoiceFallbackDialog
          plugin={voiceChoices.plugin}
          model={voiceChoices.model}
          onRecord={beginVoiceRecording}
          onOpenPlugins={onOpenPackages && (() => { setVoiceChoices(null); onOpenPackages(); })}
          onClose={() => setVoiceChoices(null)}
        />,
        document.body,
      )}
      {previousDraft && <Notice actions={<>
        <button type="button" onClick={recoverPreviousDraft}>{t('sync.restoreDraft')}</button>
        <button type="button" onClick={() => setPreviousDraft(null)}>{t('sync.discardDraft')}</button>
      </>}>{t('sync.previousDraft')}</Notice>}
      {patchUploading && <Notice>{t('patch.importing')}</Notice>}
      {attachError && (
        <Notice tone="error" onDismiss={() => setAttachError(null)}>{attachError}</Notice>
      )}
      <PendingImages images={pendingImages} onRemove={removePendingImage} />
      {draft.references.length > 0 && <div class="session-reference-chips">
        {draft.references.map(ref => <span class="session-reference-chip" key={ref.occurrenceId} title={`${t('mention.readOnly')} · ${ref.bucket}/${ref.id}`}>
          <ChatIcon />{ref.label}<button type="button" aria-label={t('mention.remove')} onClick={() => {
            setInput(input.slice(0, ref.start) + input.slice(ref.end), ref.start);
            textareaRef.current?.focus();
          }}><CloseIcon size={12} /></button>
        </span>)}
      </div>}
      {atOpen && (
        <div class="at-popover" ref={atRef}>
          <div class="at-tabs" role="tablist" aria-label={t('mention.title')}>
            {(['files', 'sessions'] as const).map(kind => <button type="button" role="tab"
              aria-selected={atKind === kind} class={atKind === kind ? 'active' : ''}
              onClick={() => { setAtKind(kind); setAtIndex(0); }}
              onMouseDown={e => { e.preventDefault(); e.stopPropagation(); setAtKind(kind); setAtIndex(0); }}
              >{t(`mention.${kind}`)}</button>)}
          </div>
          {atKind !== 'files' && atSessionError && <div class="at-empty">{t('mention.error')}</div>}
          {atMenuLoading && <div class="at-loading">{t('attach.skillsLoading')}</div>}
          {!atMenuLoading && atRows.map((item, i) => (
            <button
              key={item.session ? `s:${item.session.project_hash}/${item.session.id}` : (item.up ? 'up:' : item.is_dir ? 'd:' : 'f:') + item.name}
              class={'at-row' + (i === atIndex ? ' active' : '')}
              // stopPropagation: this mousedown is an INSIDE click. Without it the
              // event bubbles to the document click-outside handler, whose
              // `contains(target)` guard fails once `setAtMention` clears+refetches
              // the list (the clicked row detaches), so it wrongly closes the menu —
              // a directory then can't drill in via mouse (keyboard was immune since
              // it never triggers a document mousedown). preventDefault keeps focus.
              onMouseDown={(e) => { e.preventDefault(); e.stopPropagation(); chooseAtRow(item); }}
              onMouseEnter={() => setAtIndex(i)}
              type="button"
              title={item.session ? `${item.session.working_dir} · ${item.session.id}` : item.up ? '..' : (item.full ?? atDirPart + item.name + (item.is_dir ? '/' : ''))}
            >
              <span class="at-icon">{item.session ? <ChatIcon /> : item.up ? <ArrowUp size={14} /> : item.is_dir ? <FolderIcon size={14} /> : <FileIcon size={14} />}</span>
              <span class="at-name">{item.session ? `${t('mention.sessionLabel')} · ${!item.session.name || item.session.name.startsWith('session-') ? `${t('mention.unnamedSession')} · ${new Date(item.session.updated_at * 1000).toLocaleString()}` : item.session.name}` : item.up ? '..' : item.name.replace(/\/$/, '').split('/').pop()}</span>
              {!item.session && !item.up && <small class="at-session-meta">{(item.full ?? atDirPart + item.name).replace(/\/$/, '').split('/').slice(0, -1).join('/')}</small>}
              {item.session && <small class="at-session-meta">{item.session.working_dir} · {new Date(item.session.updated_at * 1000).toLocaleString()}</small>}
            </button>
          ))}
          {!atMenuLoading && atRows.length === 0 && (
            <div class="at-empty">{t('mention.empty')}</div>
          )}
        </div>
      )}
      {hooksOpen && <HooksDialog key={sessionId} onClose={() => setHooksOpen(false)} />}
      {slashOpen && (
        <div class="slash-popover" ref={slashRef}>
          {(slashQuery || slashSkillsOnly) && slashLoading && <div class="at-empty">{t('attach.skillsLoading')}</div>}
          {(slashQuery || slashSkillsOnly) && slashFailed && <button type="button" class="slash-row" onMouseDown={(e) => { e.preventDefault(); e.stopPropagation(); void refreshSkills(); }}><WarningIcon /><span class="slash-name">{t(slashSkills?.length ? 'skills.refreshFailedRetry' : 'skills.loadFailedRetry')}</span>{slashError && <span class="slash-desc">{slashError}</span>}</button>}
          {!slashLoading && !slashFailed && slashItems.length === 0 && <div class="at-empty">{t(slashSkillsOnly && slashSkills?.length === 0 ? 'attach.skillsEmpty' : 'mention.empty')}</div>}
          {slashItems.map((item, i) => {
            const ItemIcon = item.kind === 'skill' ? SparklesIcon : SLASH_ICONS[item.name] ?? TerminalIcon;
            return <button
              key={`${item.kind}:${item.name}`}
              class={'slash-row' + (i === slashIndex ? ' active' : '')}
              // stopPropagation for the same reason as the @-menu rows above: keep
              // this inside-click from reaching the document click-outside handler.
              onMouseDown={(e) => { e.preventDefault(); e.stopPropagation(); pickSlashItem(item); }}
              onMouseEnter={() => setSlashIndex(i)}
              type="button"
              title={item.description || ''}
            >
              <ItemIcon size={16} />
              <span class="slash-name">{item.title ?? item.display_name ?? `/${item.name}`}</span>
              <span class="slash-desc">{item.description}</span>
              {(item.title || item.display_name || item.usage) && <span class="slash-command">{(item.title || item.display_name) && `/${item.name}`}{item.usage && ` ${item.usage}`}</span>}
            </button>;
          })}
          {!slashQuery && !slashSkillsOnly && <div class="slash-hint">{t('slash.more')}</div>}
        </div>
      )}
      <textarea
        ref={textareaRef}
        class="message-input"
        rows={2}
        placeholder={t('chat.inputPlaceholder')}
        value={input}
        enterkeyhint={coarsePointer ? 'enter' : 'send'}
        onInput={handleInput}
        onKeyDown={handleKeyDown}
        onCompositionStart={handleCompositionStart}
        onCompositionEnd={handleCompositionEnd}
        onPaste={handlePaste}
      />
      <div class="input-footer">
        <div class="input-footer-primary">
          <AttachMenu
            onOpenSkills={() => onOpenPage('skills')}
            onPickFile={() => setShowFilePicker(true)}
            onImportPatch={uploadPatch}
            onManageSpecs={()=>setSpecPicker('list')}
            patchDisabled={!sessionId || busy || patchUploading}
            onAddImages={addImageFiles}
          />
          <ModeSelector
            value={modeState.pendingMode ?? chatTurnMode ?? modeState.displayMode}
            disabled={Boolean(modeState.pendingMode)}
            onChange={(m) => switchMode(m)}
          />
          <button
            class={'btn-sync' + (synced ? ' active' : '')}
            disabled={compacting}
            onClick={toggleSync}
            title={terminalView === 'here' ? t('sync.follows') : terminalView === 'beside' ? t('sync.beside') : synced ? t('sync.on') : t('sync.off')}
            aria-label={t('sync.toggle')}
            aria-pressed={synced}
          >
            <SyncIcon size={16} />
            <span class="btn-sync-label">{t(synced ? 'sync.label' : 'sync.labelOff')}</span>
          </button>
          {waitingForConnection ? (
            <ConnectionStatus key={sessionId ?? ''} missing={relayWaiting && relaySessionMissing}
              retry={sync && relayWaiting ? startLiveStream
                : chatRecovery === 'discovery_failed' ? () => retryDiscovery.current?.() : undefined} />
          ) : !recoveryPolicy.allowSend && (
            <span class="connection-status" role="status"
              title={t(chatRecovery === 'detached_active' ? 'chat.sessionBusy' : 'chat.recoveryBlocked')}>
              {t(chatRecovery === 'detached_active' ? 'chat.backgroundActive' : 'chat.statusUnknown')}
            </span>
          )}
          <span class="footer-spacer" />
          {sendReady && tokens && (
            <span class="footer-tokens">
              {(tokens.total / 1000).toFixed(1)}k tokens
            </span>
          )}
        </div>
        <div class="input-footer-actions">
          {/* 只有在安卓宿主里才有识别器可借；桌面隐藏，而不是放个点了没反应的按钮。 */}
          {hasAndroidHost() && (
            <button
              class={'btn-voice' + (voicePhase === 'recording' ? ' active' : '')}
              disabled={voicePhase === 'transcribing'}
              // 1) 有识别器就借它（最省）；没有就展开降级选项；录音中则这一下是「结束」。
              onClick={() => { void handleVoiceClick(); }}
              title={
                voicePhase === 'recording'
                  ? t('chat.voiceRecording')
                  : voicePhase === 'transcribing'
                    ? t('chat.voiceTranscribing')
                    : t('chat.voice')
              }
              aria-label={
                voicePhase === 'recording'
                  ? t('chat.voiceRecording')
                  : voicePhase === 'transcribing'
                    ? t('chat.voiceTranscribing')
                    : t('chat.voice')
              }
            >
              {/* lucide `mic` */}
              <svg
                width="16"
                height="16"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
                stroke-linejoin="round"
                aria-hidden="true"
              >
                <path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z" />
                <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
                <path d="M12 19v3" />
              </svg>
            </button>
          )}
          <ModelSelector
            effortBlocked={(!sync && busy) || Boolean(modeState.pendingMode)}
            onError={pushCommandNotice}
            value={provider}
            runtime={sync || busy ? runtimeModel : null}
            currentTurn={sync ? currentTurnModel : busy && provider !== runtimeModel?.provider ? runtimeModel : null}
            liveEffort={reasoningEffort?.provider === provider ? reasoningEffort.effort : undefined}
            onEffortChange={(provider, effort) => setReasoningEffort({provider, effort})}
            onChange={(p) => switchProvider(p)}
            onDefaultChange={followDefaultProvider}
            openRequest={modelMenu}
            onOpened={modelMenuOpened}
            onModels={keepModels}
            onManage={onOpenModelSettings}
            onSignIn={onSignIn}
          />
          <div class="input-turn-controls">
            {canStop || canStopCompaction ? (
              <>
                {/* /live folds this into the active turn; /chat queues it for the next turn. */}
                {sendReady && (input.trim() || pendingImages.length > 0) && (
                  <button
                    class="btn-send"
                    onPointerDown={toolbarHold.onPointerDown}
                    onPointerUp={toolbarHold.onPointerUp}
                    onPointerCancel={toolbarHold.onPointerCancel}
                    onClick={sendMessage}
                    disabled={canStopCompaction}
                    title={t(canStop ? 'chat.queue' : 'chat.send')}
                    aria-label={t(canStop ? 'chat.queue' : 'chat.send')}
                  >
                    <ArrowUp />
                  </button>
                )}
                <button class="btn-stop"
                  // Keep a compact Stop from moving under the pointer when
                  // :focus-within would otherwise expand the whole toolbar.
                  onPointerDown={(e) => e.preventDefault()}
                  onClick={handleStop} title={t(goalProgress?.active ? 'chat.stop' : 'chat.stopKey')} aria-label={t('chat.stop')}>
                  <span class="stop-square" />
                </button>
              </>
            ) : canContinue ? (
              <button class="btn-send" onClick={continueTurn}
                onPointerDown={toolbarHold.onPointerDown}
                onPointerUp={toolbarHold.onPointerUp}
                onPointerCancel={toolbarHold.onPointerCancel}
                disabled={Boolean(modeState.pendingMode) || compacting}
                title={t('chat.continueTurn')} aria-label={t('chat.continueTurn')}>
                <svg width="18" height="18" viewBox="0 0 18 18" aria-hidden="true">
                  <path fill="currentColor" d="M5 2.5v13L16 9z" />
                </svg>
              </button>
            ) : (
              <button
                class="btn-send"
                onPointerDown={toolbarHold.onPointerDown}
                onPointerUp={toolbarHold.onPointerUp}
                onPointerCancel={toolbarHold.onPointerCancel}
                onClick={sendMessage}
                disabled={compacting || !sendReady || Boolean(modeState.pendingMode) || (!input.trim() && pendingImages.length === 0)}
                title={sendReady ? t('chat.send') : waitingForConnection ? t('auth.recover.checking') : t('chat.recoveryBlocked')}
                aria-label={sendReady ? t('chat.send') : waitingForConnection ? t('auth.recover.checking') : t('chat.recoveryBlocked')}
              >
                <ArrowUp />
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );

  // cwd 面包屑（点击切目录）：对话里在输入框下方，落地页在输入框上方——先选在哪里干活。
  const cwdChip = (
      <button class="input-cwd" onClick={() => onOpenCwd?.()} title={t('header.switchCwd')}>
        <svg class="input-cwd-icon" width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true">
          <path
            d="M1.8 4.2c0-.66.54-1.2 1.2-1.2h2.7l1.3 1.5h5.2c.66 0 1.2.54 1.2 1.2v5.9c0 .66-.54 1.2-1.2 1.2H3c-.66 0-1.2-.54-1.2-1.2z"
            stroke="currentColor"
            stroke-width="1.2"
            stroke-linejoin="round"
          />
        </svg>
        {cwd ? (
          <span class="input-cwd-path">{projPath}</span>
        ) : (
          <span class="input-cwd-path muted">{t('header.noCwd')}</span>
        )}
        <GitBranch cwd={cwd || ''} />
        <span class="input-cwd-chevron"><ChevronDown /></span>
      </button>
  );
  const keyboardHint = <span class="input-hint">{t(coarsePointer ? 'chat.kbdHintMobile' : (busy && canStop) || canStopCompaction ? 'chat.kbdHintRunning' : 'chat.kbdHint')}</span>;
  const inputSubbar = <div class="input-subbar">{cwdChip}{keyboardHint}</div>;

  const cacheHit = turnStats ? turnCacheHit(turnStats) : null;
  const turnStatsText = turnStats ? [
    t('stats.counts', { rounds: turnStats.rounds, tools: turnStats.tool_calls }),
    t('stats.duration', { duration: formatTurnDuration(turnStats.duration_ms) }),
    cacheHit !== null ? t('stats.cacheHit', { percent: cacheHit }) : null,
    turnTokensReported(turnStats) ? t('stats.tokens', {
      input: formatTurnTokens(turnStats.prompt_tokens),
      output: formatTurnTokens(turnStats.completion_tokens),
    }) : null,
  ].filter((part): part is string => part !== null).join(' · ') : null;
  const turnStatsLine = turnStats && !busy && (
    <div class="turn-stats" role="status">
      {turnStatsText}
    </div>
  );

  // 文件选择器模态（落地态与常规态共用一份）。
  const filePickerModal = showFilePicker && (
    <FilePicker
      current={cwd}
      onPick={handlePickFile}
      onClose={() => setShowFilePicker(false)}
    />
  );

  // Live-session PermissionCard: shown when in sync mode and a permission_request arrives.
  // Uses onDecide to call /live/permission instead of /chat/permission.
  const livePermissionCard = livePending && (
    <PermissionCard
      key={`live:${livePending.approval_id}`}
      req={{ session_id: '', tool_name: livePending.tool_name, reason: livePending.reason, call_id: livePending.call_id, arguments: livePending.arguments, allow_all_bash: livePending.allow_all_bash, once: livePending.once, can_edit_command: livePending.can_edit_command, project_rule: livePending.project_rule }}
      onDone={() => setLiveApprovals((pending) => pending.filter((request) => request.approval_id !== livePending.approval_id))}
      onDecide={async (decision, toolName, command) => { const result = await postLivePermission(decision, toolName, livePending.call_id, livePending.approval_id, liveSessionIdRef.current, command); return result.accepted; }}
    />
  );

  // `/chat` owns its pending approval in App, but presentation belongs to the
  // same composer seat as `/live` interactions.
  const run = menuRun.current;
  const prompt = menuPrompts[0];
  const approval = prompt?.type === 'approval' ? prompt : null;
  const menuPermissionCard = !sync && run?.session === sessionId && run && approval ? (
    <PermissionCard key={approval.approval_id} req={{...approval,session_id:run.session}}
      onCancelCommand={cancelMenuRun}
      onDecide={decision => {
        if (decision === 'allow') run.refreshHistory = true;
        return answerMenuPrompt(run.session,run.menu,approval.approval_id,{allow:decision === 'allow'});
      }}
      onDone={() => setMenuPrompts(items => items.filter(item => item.approval_id !== approval.approval_id))}
    />
  ) : null;
  const menuQuestionCard = !sync && run && run.session === sessionId && prompt?.type === 'question' ? (
    <UserInputCard key={prompt.approval_id} req={{...prompt.payload,type:'user_input_request',request_id:prompt.request_id}}
      submitAnswer={async question => ({accepted:await answerMenuPrompt(run.session,run.menu,prompt.approval_id,{question})})}
      onDone={() => setMenuPrompts(items => items.filter(item => item.approval_id !== prompt.approval_id))}
    />
  ) : null;
  const chatPermissionCard = pendingPermission && (
    <PermissionCard
      key={`chat:${pendingPermission.session_id}:${pendingPermission.approval_id ?? pendingPermission.call_id}`}
      req={pendingPermission}
      onDone={() => onPermissionResolved?.(pendingPermission.call_id, pendingPermission.approval_id)}
    />
  );

  // Shared structured-input card for `/chat` and `/live`.
  const userInputCard = userInputReq && (
    <UserInputCard
      key={userInputReq.viewKey}
      req={userInputReq}
      onDone={() => setUserInputReq((current) => completeUserInputRequest(current, userInputReq))}
      submitAnswer={(body) => postUserInputAnswer(userInputReq, body)}
    />
  );

  // The kernel event precedes the authoritative terminal by design. Keep the
  // Keep the card mounted while its control-plane acknowledgement is pending so
  // loading/error state can render. Gate the action — not mounting — on `busy`:
  // the runtime accepts a resolution only after the interrupted turn is idle.
  const policyInterventionCard = policyIntervention && (
    <PolicyInterventionCard
      intervention={policyIntervention}
      busy={busy}
      onClose={() => setPolicyIntervention(null)}
      onResolve={async (action) => {
        if (sync) {
          await postLivePolicyInterventionResolution(
            policyIntervention.intervention_id,
            action,
            activeIdRef.current,
          );
        }
        pushCommandNotice(t(
          action === 'complete_externally'
            ? 'policyRecovery.completedLocally'
            : action === 'skip_step'
              ? 'policyRecovery.skippedLocally'
              : 'policyRecovery.endedLocally',
        ));
        return true;
      }}
    />
  );

  // A runtime should expose only one pending human decision. This ordering is
  // defensive against stale cross-channel UI state and keeps recovery actions
  // reachable before approvals and questions.
  const blockingInteraction = policyInterventionCard
    ?? livePermissionCard
    ?? menuQuestionCard
    ?? menuPermissionCard
    ?? chatPermissionCard
    ?? userInputCard;
  const tail = messages[messages.length - 1];
  const runningTool = busy && tail?.role === 'assistant'
    ? tail.parts.find(part => part.kind === 'tool' && part.tool.status === 'pending') : undefined;
  const running = !compression && !blockingInteraction && runningTool?.kind === 'tool' ? runningTool.tool : undefined;
  // The steps are behind the turn's row, so what is going on is said here: what
  // for, then how far it is, or what it is until it says.
  const runningDetail = running && (running.progress
    || (running.intent && (running.detail ?? formatToolDetail(running.name, running.args))))?.split('\n')[0];
  const activity = compression ? t('context.summarizing')
    : !busy || blockingInteraction ? null
    : running ? running.intent ?? runningLabel(running, t)
    : modelPhase === 'retrying' ? t('chat.retrying')
    : modelPhase === 'replying' ? t('chat.replying') : t('chat.waiting');
  const activityBar = activity && <ConversationActivity label={activity} detail={runningDetail} compression={compression} hint={sendHeld && compacting ? t('context.sendHeld') : undefined} />;
  // Any message takes a paused goal up again; this sends one, leaving the draft alone.
  const canResumeGoal = !busy && !canStop && !compacting && sendReady && !blockingInteraction && !modeState.pendingMode;
  function resumeGoal() {
    if (!canResumeGoal || busyRef.current || !syncRef.current || goalRef.current?.active
      || goalRef.current?.control_id !== goalControlId || liveSessionIdRef.current !== sessionId) return;
    void deliver(t('goal.bar.resumePrompt'), []);
  }
  // Stopping drops the goal; one key should not, so Escape pauses it instead.
  const pausesGoal = Boolean(showGoalBar && goalProgress?.active);
  const escapeStops = ((busy && canStop) || canStopCompaction || pausesGoal) && !blockingInteraction && !browseSession && !searchOpen;
  const escapeStopRef = useRef(handleStop);
  escapeStopRef.current = pausesGoal && goalBarSession && goalControlId ? async () => {
    try { await postLiveGoalAction(goalBarSession, goalControlId, 'pause'); }
    catch (error) { pushCommandNotice(t('goal.bar.actionFailed', { message: error instanceof Error ? error.message : String(error) })); }
  } : handleStop;
  useEffect(() => {
    if (!escapeStops) return;
    // Once is enough: a second press while the stop is under way adds nothing.
    let stopped = false;
    return connectEscapeStop(() => {
      if (stopped || conversationStopOwner(sessionId ?? '')) return;
      stopped = true;
      void escapeStopRef.current().finally(() => { stopped = false; });
    });
  }, [escapeStops, sessionId, liveTurnRevision]);
  const stopShortcutEligible = sync && busy && !blockingInteraction && !browseSession && !searchOpen && !slashOpen && !atOpen;
  useEffect(() => {
    if (!stopShortcutEligible || !sessionId) return;
    return watchConversationStop(sessionId, () => {
      const controller = new AbortController();
      let disconnect: (() => void) | undefined;
      void getStoppableTurn(sessionId, controller.signal).then(turn => {
        if (!turn || controller.signal.aborted) return;
        disconnect = connectConversationStop(sessionId, () => {
          void postLiveStop(sessionId, turn).catch(error => {
            if (!controller.signal.aborted) pushCommandNotice(t('chat.cancelFailed', { error: String(error) }));
          });
        });
      }).catch(() => { /* No confirmed target until the next live transition. */ });
      return () => { controller.abort(); disconnect?.(); };
    });
  }, [sessionId, stopShortcutEligible, liveTurnRevision]);
  // Keep the actual interaction mounted when its presentation seat moves between
  // the live view and history browser (including partially entered answers).
  const [interactionHost] = useState(() => document.createElement('div'));
  function interactionSeat(node: HTMLDivElement | null) {
    if (node && interactionHost.parentNode !== node) node.appendChild(interactionHost);
  }
  function withInteraction(view: ComponentChildren) {
    const deferred = sessionSwitchNotice === t('browse.switchBusy');
    // Rollback can change the ID before the sidebar supplies its metadata.
    // Never put the rejected destination's name in the "still in" message.
    const name = activeSession?.id === sessionId ? activeSession?.name?.trim() : null;
    const label = name && name.length > 36 ? Array.from(name).slice(0, 35).join('') + '…' : name;
    let notice = sessionSwitchNotice;
    if (deferred && blockingInteraction) {
      notice = blockingInteraction === livePermissionCard || blockingInteraction === chatPermissionCard || blockingInteraction === menuPermissionCard
        ? t('browse.switchApproval') : t('browse.switchInteraction');
    } else if (deferred && label) {
      notice = t('browse.switchStayed', { name: label });
    }
    return <>
      {modelNotice && <Notice class="session-switch-notice">{modelNotice}</Notice>}
      {notice && <Notice tone="warning" class="session-switch-notice"
        onDismiss={() => { setSessionSwitchNotice(null); setSwitchRetryTarget(null); }}
        actions={switchRetryTarget && deferred && <button
          disabled={busy || blockingInteraction != null}
          onClick={() => onSessionId(switchRetryTarget)}>{t('browse.retrySwitch')}</button>}>
        {notice}
      </Notice>}
      {view}{createPortal(blockingInteraction, interactionHost)}
    </>;
  }
  const hasBlockingInteraction = blockingInteraction != null;
  const wasBlockingInteractionRef = useRef(false);

  useEffect(() => {
    const wasBlocking = wasBlockingInteractionRef.current;
    wasBlockingInteractionRef.current = hasBlockingInteraction;
    if (!wasBlocking || hasBlockingInteraction) return;

    const frame = requestAnimationFrame(() => {
      textareaRef.current?.focus();
    });
    return () => cancelAnimationFrame(frame);
  }, [hasBlockingInteraction]);

  // Compressing counts as executing: rebinding to another session would cut it short.
  const executing = busy || hasBlockingInteraction || compacting;
  useEffect(() => { onExecutionState?.(executing); }, [executing, onExecutionState]);
  const pendingWork = compacting || Boolean(goalProgress?.active) || Boolean(loopProgress?.active)
    || (sync ? liveQueue.some((item) => !item.recovered) : queued.length > 0);
  // With a terminal embedded the turn keeps its runtime when this page moves on.
  // So does a question the runtime asked: it is shown again on coming back.
  // A goal, a loop, a compression and the queue are the runtime's and go on too.
  // Anything only this page would lose holds it: another card, or something
  // sent that the runtime has not taken up yet.
  const runtimeAsks = hasBlockingInteraction && (blockingInteraction === livePermissionCard
    || (blockingInteraction === userInputCard && userInputReq?.response_transport === 'live'));
  const mayLeaveRunning = sync && terminalView !== null && (!hasBlockingInteraction || runtimeAsks)
    && pendingSteers.length === 0 && queueSending === 0 && commandSince === null;
  const terminalAsks = hasBlockingInteraction && terminalView === 'here';
  useLayoutEffect(() => { onRuntimeState?.({ shared: sync, pendingWork, compacting, mayLeaveRunning, terminalAsks }); },
    [sync, pendingWork, compacting, mayLeaveRunning, terminalAsks, onRuntimeState]);

  // 落地页的三个建议：点击把文本填入输入框并聚焦（不自动发送，便于二次编辑）。
  const suggestions = [
    { Icon: ReviewIcon, label: t('chat.chipReview'), hint: t('chat.chipReviewHint'), insert: '/review ' },
    { Icon: FolderIcon, label: t('chat.chipExplain'), hint: t('chat.chipExplainHint'), insert: t('chat.chipExplainInsert') },
    { Icon: SuccessIcon, label: t('chat.chipTest'), hint: t('chat.chipTestHint'), insert: t('chat.chipTest') },
  ];
  function fillInput(text: string) {
    setInput(text);
    requestAnimationFrame(() => {
      const ta = textareaRef.current;
      if (!ta) return;
      ta.focus();
      const pos = text.length;
      ta.setSelectionRange(pos, pos);
      ta.style.height = 'auto';
      ta.style.height = Math.min(ta.scrollHeight, 160) + 'px';
    });
  }

  if (browseSession) {
    const target = activeSession?.name || sessionId || '';
    // Held by another runtime: only a copy can be continued here.
    const held = browseActivity ?? null;
    const mayContinue = leavesRunning({ mayLeaveRunning, terminalAsks }, browseSession.in_terminal === true);
    const description = held === 'running' ? t('browse.heldRunning')
      : held === 'waiting' ? t('browse.heldWaiting')
      : held === 'open' ? t('browse.heldOpen')
      : t(mayContinue ? hasBlockingInteraction ? 'browse.leaveAsking' : 'browse.leaveRunning' : busy || hasBlockingInteraction ? 'browse.background' : compacting ? 'browse.compacting' : 'browse.ready', { name: target });
    return withInteraction(<>
      <SessionBrowse key={`${browseSession.project_hash}/${browseSession.id}`} session={browseSession}
        live={held === 'running' || held === 'waiting'} onReadingEnd={onBrowseReadingEnd}
        renderMessages={(raw, viewport, executing) => <BrowseMessagesView messages={sessionMessagesToDisplay(raw, false)}
          projectHash={browseSession.project_hash} sessionId={browseSession.id} cwd={browseSession.working_dir || cwd} viewport={viewport} executing={executing}
          activity={held === 'waiting' ? 'waiting' : held === 'running' ? 'running' : 'syncing'} />} />
      <div class="input-container session-browse-composer">
        <div class="session-browse-notice session-browse-card" role="status">
          <svg class="session-browse-lock" width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
            <rect x="5" y="10" width="14" height="11" rx="3" /><path d="M8 10V7a4 4 0 0 1 8 0v3" />
          </svg>
          <div class="session-browse-summary">
            <strong class="session-browse-label">{t('browse.label')}</strong>
            <span class="session-browse-description">{description}</span>
            {browseForkError && <span class="session-browse-description" role="alert">{browseForkError}</span>}
          </div>
          <div class="session-browse-actions">
            <button class="session-browse-return" onClick={onReturnToBound}>{t(executing ? 'browse.returnRunning' : 'browse.returnCurrent')}</button>
            {!executing && held && <button class="session-browse-continue" disabled={browseForking} onClick={onForkBrowse}>{t('browse.forkContinue')}</button>}
            {(!executing || mayContinue) && !held && <button class="session-browse-continue" onClick={onContinueBrowse}>{t('browse.continue')}</button>}
          </div>
        </div>
      </div>
      {blockingInteraction && <div class="interaction-dock-seat" ref={interactionSeat} aria-label={target}></div>}
    </>);
  }

  if (landing) {
    return withInteraction(
      <>
        <div class="chat-landing">
          <div class="landing-inner">
            <div class="landing-before">
              <FestiveBanner />
              <BrandMark size={44} />
              <h1 class="landing-headline">{t('chat.greeting')}</h1>
            </div>
            <div class="landing-input">
              {activityBar}
              {blockingInteraction ? (
                <div class="interaction-dock-seat" ref={interactionSeat}></div>
              ) : (
                <>
                  {inputDock}
                  {sessionId && <ComposerOverlays session={sessionId} invocation={activePopup} />}
                  {inputBox}
                </>
              )}
            </div>
            <div class="landing-after">
              {!blockingInteraction && <>
                <div class="landing-workspace">{cwdChip}{keyboardHint}</div>
                <div class="landing-suggestions">
                  {suggestions.map(({ Icon, label, hint, insert }) => (
                    <button key={label} type="button" class="landing-suggestion" onClick={() => fillInput(insert)}>
                      <Icon /><strong>{label}</strong><span>{hint}</span>
                    </button>
                  ))}
                </div>
                {onOpenPackages && <LandingRuntimes onOpen={onOpenPackages} />}
              </>}
            </div>
          </div>
        </div>
        {filePickerModal}
      </>
    );
  }

  return withInteraction(
    <>
      <FestiveBanner compact />
      {/* Message timeline */}
      <div class="messages-container" data-conversation-session={sessionId ?? ''} data-conversation-region="chat" ref={scrollRef} onScroll={onTimelineScroll}
        onWheel={interactWithTimeline}
        onTouchStart={interactWithTimeline}
        onTouchMove={interactWithTimeline}
        onPointerDown={interactWithTimeline}
        onKeyDown={interactWithTimeline}>
        <div class="timeline-inner">
        <HistoryLoading active={serverHistoryLoading} />
        {serverHistoryError?.session === serverHistory.session && <Notice tone="warning" class="history-page-error" actions={
          <button onClick={() => serverHistoryError.expired ? window.location.reload() : void loadServerHistory(true)}>
            {t(serverHistoryError.expired ? 'chat.historyRefresh' : 'chat.historyRetry')}
          </button>}>
          {t(serverHistoryError.expired ? 'chat.historyChanged' : 'chat.historyPageFailed')}
        </Notice>}

        {sessionId && activeSession?.id === sessionId && activeSession.project_hash && <CompactionHistory
          key={`${activeSession.project_hash}/${sessionId}`}
          projectHash={activeSession.project_hash} sessionId={sessionId} messages={messages} reset={historyReset}
          canLoadBefore={!serverHistory.cursor && (historyDisplay.active || range.start <= liveFrom)} compact={compactTimeline}
          focusTurn={historyTarget?.scope === navigationScope ? historyTarget : null}
          viewport={() => scrollRef.current} onBeforeRead={releaseNavigationFollow} onNavigate={navigateNode}
          isNavigating={() => performance.now() < timelineIgnoreScrollRef.current}
          onWindow={(active, showLive, liveStart) => {
            setHistoryDisplay({ active, showLive, liveStart });
            if (!active) setActiveHistoryTurn(null);
          }}
          onReadingTurn={id => setActiveHistoryTurn(previous => previous === id ? previous : id)}
          renderTurn={(turn, onEdges) => <HistoricalTurnView turn={turn} compact={compactTimeline} sessionId={sessionId} cwd={cwd} search={search}
            viewport={() => scrollRef.current} onBeforeRead={releaseNavigationFollow} onEdges={onEdges} />}
        />}

        <HistoryLoading active={page.loading || (initialHistory === 'loading' && messages.length > 0)} />
        {(page.error || timelineSearch.error) && <Notice tone="error" actions={<button onClick={page.retry}>{t('chat.historyRetry')}</button>}>{t('chat.historyFailed')}</Notice>}
        {loadingConversation && (
          <SkeletonConversation label={t(awaitingMetadata ? 'chat.loadingMetadata' : 'chat.loadingHistory')} />
        )}

        {messages.length === 0 && historyHint && <div class="messages-empty">{historyHint}</div>}

        {(() => {
          const assistantTurnEnds = assistantTurnEndFlags(messages);
          const turnArtifacts = artifactsByAssistantIndex(messages);
          const firstVisible = new Map<string, number>();
          const visibleIndexes = new Set(visibleMessages.map(item => item.origIdx));
          for (const { origIdx } of visibleMessages) {
            const process = processes.get(origIdx);
            if (process && !firstVisible.has(process.key)) firstVisible.set(process.key, origIdx);
          }

          return visibleMessages.map(({ msg, origIdx }) => {
            const isLast = origIdx === lastIdx;
            const setMatchRef = (el: HTMLElement | null) => {
              matchRefs.current[origIdx] = el;
              if (el && msg.turnAnchorId) el.dataset.turnAnchor = msg.turnAnchorId;
              else if (el) delete el.dataset.turnAnchor;
            };
            const timeLabel = formatMsgTime(msg.ts);
            const isActiveSearchMatch = origIdx === navHighlight || (searchOpen && searchTrim ? (origIdx === matchPositions[matchIdx]) : false);

            // The row of a turn stands above all of it, so above a message sent into
            // it when that is the first thing of it here.
            const process = processes.get(origIdx);
            const processKey = process ? `${activeIdRef.current ?? sessionId}/${process.key}` : '';
            const hasRow = process && hasProcessRow(process) && !searchTrim
              && (!process.foldable || visibleIndexes.has(process.last));
            const view = hasRow ? viewOf(process) : 'all';
            const toggle = hasRow && firstVisible.get(process.key) === origIdx
              ? <TurnProcessToggle process={process} expanded={view === 'all'}
                  onToggle={() => setProcessExpanded(prev => ({ ...prev, [processKey]: view !== 'all' }))} /> : null;

            if (msg.role === 'user') {
              return (
                <Fragment key={origIdx}>{toggle}<UserMessageView
                  msg={msg}
                  searchRef={setMatchRef}
                  timeLabel={timeLabel}
                  search={search}
                  isActiveSearchMatch={isActiveSearchMatch}
                  steerPending={isSteerPending(msg.pendingSteerId, pendingSteers)}
                  onSpec={()=>void chooseMessageSpec(msg)}
                  specDisabled={busy||specActionBusy}
                  onEdit={() => {
                    setInput(current => [messageText(msg), current].filter(Boolean).join('\n'));
                    if (msg.images?.length) restoreImages(msg.images);
                    requestAnimationFrame(() => textareaRef.current?.focus());
                  }}
                /></Fragment>
              );
            }

            // system messages render as a standalone notice row (no copy button,
            // no turn grouping, no streaming cursor).
            if (msg.role === 'system') {
              const notice = msg.parts[0];
              if (notice?.kind === 'notice' && notice.tone) {
                return <div key={origIdx} ref={setMatchRef} class={isActiveSearchMatch ? 'is-active-search-match' : ''}>
                  <Notice class="msg-notice" tone={notice.tone}>{highlightText(notice.text, search)}</Notice>
                </div>;
              }
              const fullText = msg.parts.map((p) => (p.kind === 'notice' ? p.text : '')).join('');
              const sysCls = (msg.contextSummary ? 'msg-notice context-summary-note' : 'msg-notice command-output') + (isActiveSearchMatch ? ' is-active-search-match' : '');
              return (
                <div class={sysCls} key={origIdx} ref={setMatchRef}>
                  {highlightText(fullText, search)}
                </div>
              );
            }

            // One user turn → one terminal assistant row. Compute this once over
            // the complete message sequence so intermediate rounds cannot each render
            // copy/time controls and system notices remain transparent.
            const isLastInTurn = assistantTurnEnds[origIdx] === true;

            const wordsOnly = view === 'answer' && process && origIdx === process.before && origIdx !== process.last;
            if (view === 'answer' && process && origIdx !== process.last && !wordsOnly) {
              return <Fragment key={origIdx}>{toggle}</Fragment>;
            }
            const finalOnly = !wordsOnly && process && (view === 'answer' || (origIdx === process.last && !timeline.processIndexes.has(origIdx)));
            const summary = finalOnly ? processSummary(msg) : undefined;
            const displayMessage = wordsOnly ? { ...msg, parts: lastWords(msg.parts) } : summary ? { ...msg, parts: summary.hasAnswer ? msg.parts.slice(summary.finalStart) : [] } : msg;
            return (
              <Fragment key={origIdx}>{toggle}<AssistantMessageView
                msg={isLastInTurn && process?.retryDiagnostics ? { ...displayMessage, retryDiagnostics: process.retryDiagnostics } : displayMessage}
                turnKey={process?.key ?? String(origIdx)}
                isLast={isLast}
                busy={busy}
                lastIdx={lastIdx}
                isLastInTurn={isLastInTurn}
                copyText={() => copyAssistantTurn(origIdx)}
                fileChanges={fileChanges.get(origIdx)} artifacts={turnArtifacts.get(origIdx) ?? []}
                webSources={turnWebSources.get(origIdx)}
                sessionId={sessionId}
                cwd={cwd}
                searchRef={setMatchRef}
                timeLabel={timeLabel}
                search={search}
                isActiveSearchMatch={isActiveSearchMatch}
                pollGroups={pollGroups}
                toolRuns={toolRuns}
                stepsAway={view === 'words'} saidInTurn={process?.said}
              />{isLastInTurn && !(busy && isLast) && turnTailAnchors.has(origIdx) &&
                <LiveTurnTail project={activeSession?.project_hash} session={sessionId} call={turnTailAnchors.get(origIdx)} />}
              </Fragment>
            );
          });
        })()}


        {historyDisplay.showLive && pendingSteers.some((item) => item.confirmed) && (
          <div class="steer-pending-status" role="status">
            {t('chat.steerPending', {
              count: pendingSteers.filter((item) => item.confirmed).length,
            })}
          </div>
        )}

        </div>
        {/* Zero-height sticky seat, following Harness: the control belongs to the
            conversation scroller and is centered on the same content lane. */}
        {showJumpBtn && !loadingConversation && (
          <div class="jump-to-bottom-slot">
            <button
              class="jump-to-bottom"
              onClick={() => scrollToBottom('smooth')}
              title={t('chat.jumpToBottom')}
              aria-label={t('chat.jumpToBottom')}
            >
              <ArrowDown />
            </button>
          </div>
        )}
      </div>

      <TurnNavRail key={`${activeSession?.project_hash ?? ''}/${sessionId ?? ''}`}
        items={navTurns} activeIndex={activeNavIndex} activeHistoryTurn={atBottomRef.current ? null : activeHistoryTurn}
        projectHash={activeSession?.id === sessionId ? activeSession.project_hash : undefined}
        sessionId={sessionId ?? undefined} streaming={busy}
        onTranscript={turns => setRecorded({ scope: navigationScope, turns })}
        onNavigate={navigateTurn} onHistory={navigateHistoricalTurn} />

      {/* 浮动搜索框:默认隐藏,Cmd/Ctrl+F 呼出,Esc/× 关闭。仿浏览器 Find-in-page 样式:
          长条胶囊、无图标、右侧依次 ↑ ↓ ×。position:absolute 钉在容器右上角,不占布局空间。
          Enter/↓ 下一条,Shift+Enter/↑ 上一条;零匹配时计数显示提示,导航按钮隐藏。 */}
      {searchOpen && messages.length > 0 && (
        <div class="msg-search-float" role="search" aria-label={t('chat.searchPlaceholder')}>
          <input
            class="msg-search-input"
            // type="text" 而非 "search"——后者在 Firefox 仍显示默认清除按钮,
            // 与自定义 × 重复。type="text" 全浏览器一致,清除仅走自定义路径。
            type="text"
            ref={searchInputRef}
            value={search}
            placeholder={t('chat.searchPlaceholder')}
            onInput={(e) => { setSearch((e.target as HTMLInputElement).value); setMatchIdx(0); }}
            onKeyDown={(e) => {
              if (e.isComposing || e.keyCode === 229) return;
              // Enter/↓ = 下一条;Shift+Enter/↑ = 上一条。输入框内 ↑/↓ 不移动光标
              // (单行输入无光标位置歧义),直接在匹配间跳转。
              if (e.key === 'Enter') {
                if (searchTrim && matchPositions.length > 0) {
                  e.preventDefault();
                  navMatch(e.shiftKey ? -1 : 1);
                }
              } else if (e.key === 'ArrowDown' && searchTrim && matchPositions.length > 0) {
                e.preventDefault();
                navMatch(1);
              } else if (e.key === 'ArrowUp' && searchTrim && matchPositions.length > 0) {
                e.preventDefault();
                navMatch(-1);
              }
            }}
            aria-label={t('chat.searchPlaceholder')}
          />
          <span class="msg-search-count">
            {searchTrim
              ? (timelineSearch.loading ? t('chat.historyLoading') : matchPositions.length > 0
                  ? `${matchIdx + 1}/${matchPositions.length}`
                  : t('chat.searchNoMatch'))
              : ''}
          </span>
          <button
            class="msg-search-nav"
            onClick={() => navMatch(-1)}
            title={t('chat.searchPrev')}
            aria-label={t('chat.searchPrev')}
            type="button"
            disabled={!searchTrim || matchPositions.length === 0}
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <line x1="12" y1="19" x2="12" y2="5" />
              <polyline points="5 12 12 5 19 12" />
            </svg>
          </button>
          <button
            class="msg-search-nav"
            onClick={() => navMatch(1)}
            title={t('chat.searchNext')}
            aria-label={t('chat.searchNext')}
            type="button"
            disabled={!searchTrim || matchPositions.length === 0}
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <line x1="12" y1="5" x2="12" y2="19" />
              <polyline points="19 12 12 19 5 12" />
            </svg>
          </button>
          <button
            class="msg-search-close"
            onClick={closeSearch}
            title={t('chat.searchClose')}
            aria-label={t('chat.searchClose')}
            type="button"
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <line x1="18" y1="6" x2="6" y2="18" />
              <line x1="6" y1="6" x2="18" y2="18" />
            </svg>
          </button>
        </div>
      )}

      {/* Floating input */}
      {persistenceWarning && (
        <Notice tone="warning" class="persistence-warning" onDismiss={() => setPersistenceWarning(null)}>{persistenceWarning}</Notice>
      )}
      <div class="input-container">
        {/* Keep the action reachable below a long cached transcript. */}
        {historyFailed && sessionId && activeSession?.id === sessionId && activeSession.project_hash &&
          <Notice class="initial-history-error" tone={initialHistory === 'cached' ? 'warning' : 'error'} actions={
            // Leaving a focused composer folds it, which moves this button from under the press.
            <button type="button" onMouseDown={event => event.preventDefault()}
              onClick={() => void readInitialHistory(activeSession.project_hash, sessionId)}>
              {t(initialHistory === 'cached' ? 'chat.historyRefresh' : 'chat.historyRetry')}
            </button>}>
            {t(initialHistory === 'cached' ? 'chat.historyCached' : 'chat.initialHistoryFailed')}
          </Notice>}
        {metadataUnavailable && sessionId &&
          <Notice class="initial-history-error" tone="error" actions={
            <button type="button" onClick={() => window.location.reload()}>{t('chat.historyRetry')}</button>
          }>
            {t('chat.metadataFailed')}
          </Notice>}
        {showGoalBar && goalProgress && (
          <LiveGoalBar
            key={`${goalBarSession}:${goalControlId}`}
            goal={goalProgress}
            controlId={goalControlId}
            onResume={canResumeGoal ? resumeGoal : undefined}
            sampledAt={goalSampledAt}
            sessionId={goalBarSession}
          />
        )}
        {/* Attempt 0 is the ordinary check after a round, not something going wrong. */}
        {goalProgress?.recovery && (goalProgress.recovery.attempt > 0 || goalProgress.recovery.retry_in_secs > 0 || goalProgress.recovery.waiting_for_quota) && (
          <GoalRecoveryStatus recovery={goalProgress.recovery} sampledAt={goalSampledAt} />
        )}
        {loopProgress?.recovery && (
          <GoalRecoveryStatus recovery={loopProgress.recovery} sampledAt={loopSampledAt} kind="loop" />
        )}
        {goalProgress?.phase === 'paused_at_cap' && !goalProgress.recovery && (
          <Notice tone="warning" class="goal-recovery-status">{t('goal.recovery.paused')} {goalProgress.last_reason}</Notice>
        )}
        {todoPanelVisible && (todoPreview ?? todoItems).length > 0 && (
          <TodoProgressPanel items={todoPreview ?? todoItems} projectHash={activeSession?.id === sessionId ? activeSession.project_hash : undefined} sessionId={sessionId ?? undefined} sourceRevision={todoSourceRevision} />
        )}
        <div class="input-wrap">
          {activityBar}
          {blockingInteraction ? (
            <div class="interaction-dock-seat" ref={interactionSeat}></div>
          ) : (
            <>
              {inputDock}
              {sessionId && <ComposerOverlays session={sessionId} invocation={activePopup} />}
              {inputBox}
              {inputSubbar}
              {turnStatsLine}
            </>
          )}
        </div>
      </div>
      {filePickerModal}
    </>
  );
}

function TodoProgressPanel({ items, projectHash, sessionId, sourceRevision }: { items: TodoItem[]; projectHash?: string; sessionId?: string; sourceRevision: number }) {
  const t = useT();
  const [expanded, setExpanded] = useState(false);
  const current = items.find((item) => item.status === 'in_progress')?.content;
  const inProgress = items.filter((item) => item.status === 'in_progress').length;
  const pending = items.filter((item) => item.status === 'pending').length;
  const completed = items.filter((item) => item.status === 'completed').length;
  const summary = [
    inProgress > 0 ? t('todo.panel.inProgress', { n: inProgress }) : '',
    pending > 0 ? t('todo.panel.pending', { n: pending }) : '',
    completed > 0 ? t('todo.panel.completed', { n: completed }) : '',
  ].filter(Boolean).join(' · ');

  return (
    <section class={'todo-progress-panel' + (expanded ? ' expanded' : '')} aria-label={t('todo.panel.title')}>
      <button
        type="button"
        class="todo-progress-head"
        aria-expanded={expanded}
        // Keep a focused composer from collapsing under the click on narrow screens.
        onMouseDown={(event) => event.preventDefault()}
        aria-label={expanded ? t('todo.panel.collapse') : t('todo.panel.expand')}
        onClick={() => setExpanded((value) => !value)}
      >
        <svg class="todo-progress-list-icon" width="18" height="18" viewBox="0 0 18 18" fill="none" aria-hidden="true">
          <circle cx="4" cy="4" r="1.5" stroke="currentColor" stroke-width="1.4" />
          <path d="m3.2 4 0.6.7L5 3.2M8 4h7M3 9h2M8 9h7M3 14h2M8 14h7" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
        <span class="todo-progress-title">{t('todo.panel.title')} <small>{completed}/{items.length}</small></span>
        <span class="todo-progress-summary" title={summary}>{!expanded && current || summary}</span>
        <svg class="todo-progress-chevron" width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
          <path d="m4 6 4 4 4-4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
      </button>
      {expanded && (
        <ol class="todo-progress-list">
          {items.map((item, index) => (
            <li class={`todo-progress-item ${item.status}`} key={`${index}-${item.content}`}>
              <span class="todo-progress-status" role="img" aria-label={t(`todo.panel.status.${item.status}` as MsgKey)}>
                {item.status === 'completed' ? (
                  <svg width="18" height="18" viewBox="0 0 18 18" fill="none" aria-hidden="true">
                    <circle cx="9" cy="9" r="7" stroke="currentColor" stroke-width="1.5" />
                    <path d="m5.7 9.1 2.1 2.1 4.6-4.8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
                  </svg>
                ) : (
                  <span class="todo-progress-ring" aria-hidden="true" />
                )}
              </span>
              <span class="todo-progress-text">{item.content}</span>
            </li>
          ))}
        </ol>
      )}
      {expanded && projectHash && sessionId && <TodoGuidanceSources projectHash={projectHash} sessionId={sessionId} items={items} revision={sourceRevision} />}
    </section>
  );
}

/** Display history with the live message components, without projecting runtime state. */
function BrowseMessagesView({ messages, projectHash, sessionId, cwd, viewport, executing, activity }: {
  projectHash: string;
  messages: Message[]; sessionId: string; cwd: string; viewport: () => HTMLElement | null;
  executing: boolean; activity: 'running' | 'waiting' | 'syncing';
}) {
  const t = useT();
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const [active, setActive] = useState(0);
  const refs = useRef<(HTMLElement | null)[]>([]);
  const turns = deriveTurnNavigation(messages);
  const [records, setRecords] = useState<TranscriptTurn[]>([]);
  useEffect(() => {
    const controller = new AbortController();
    getSessionTranscript(projectHash, sessionId, controller.signal, { index: true })
      .then(result => { if (!controller.signal.aborted) setRecords(result.turns); })
      .catch(() => { /* Older daemons may have no transcript. */ });
    return () => controller.abort();
  }, [projectHash, sessionId, executing]);
  const fileChanges = filesByAssistantIndex(messages, records);
  const processes = turnProcesses(messages, executing);
  const current = browseActiveTurn(messages, executing);
  const ends = assistantTurnEndFlags(messages);
  const artifacts = artifactsByAssistantIndex(messages);
  const turnWebSources = useMemo(() => webSourcesByTurnEnd(messages), [messages]);
  const polls = groupEmptyPolls(messages);
  const toolRuns = useMemo(() => groupToolRuns(messages, tool => skippedStep(tool, polls)), [messages]);
  const detailed = useProcessDetail() === 'detailed';
  function updateActive() {
    const el = viewport();
    if (!el || !turns.length) return;
    if (el.scrollHeight - el.scrollTop - el.clientHeight <= 2) {
      setActive(turns.length - 1); return;
    }
    const line = el.getBoundingClientRect().top + 24;
    const spans = turns.map((turn, index) => {
      let bottom = 0;
      for (let n = turn.messageIndex; n <= turn.endIndex; n++) {
        const node = refs.current[n];
        if (node?.isConnected) bottom = Math.max(bottom, node.getBoundingClientRect().bottom);
      }
      return { index, bottom };
    });
    setActive(turnAtReadingSpan(spans, line) ?? 0);
  }
  useLayoutEffect(() => {
    const el = viewport(); if (!el) return;
    const frame = requestAnimationFrame(updateActive);
    el.addEventListener('scroll', updateActive, { passive: true });
    const observer = new ResizeObserver(updateActive);
    observer.observe(el); if (el.firstElementChild) observer.observe(el.firstElementChild);
    return () => { cancelAnimationFrame(frame); el.removeEventListener('scroll', updateActive); observer.disconnect(); };
  }, [messages, expanded]);
  const host = viewport()?.parentElement;
  return <>
    {messages.map((msg, index) => {
      const ref = (el: HTMLElement | null) => { refs.current[index] = el; };
      // This reader only prepends older pages, so distance from the tail stays stable.
      const key = messages.length - index;
      const process = processes.get(index);
      const processKey = process ? String(messages.length - process.last) : '';
      const hasRow = process && hasProcessRow(process);
      const view = hasRow ? processView(process, expanded[processKey] ?? detailed) : 'all';
      const toggle = hasRow && process.first === index
        ? <TurnProcessToggle process={process} expanded={view === 'all'}
            onToggle={() => setExpanded(previous => ({ ...previous, [processKey]: view !== 'all' }))} /> : null;
      if (msg.role === 'user') return <Fragment key={key}>{toggle}<UserMessageView msg={msg} searchRef={ref}
        timeLabel={formatMsgTime(msg.ts)} search="" isActiveSearchMatch={false} /></Fragment>;
      const wordsOnly = view === 'answer' && process && index === process.before && index !== process.last;
      if (view === 'answer' && process && index !== process.last && !wordsOnly) return <Fragment key={key}>{toggle}</Fragment>;
      const display = wordsOnly ? { ...msg, parts: lastWords(msg.parts) }
        : view === 'answer' && process ? { ...msg, parts: process.finalParts } : msg;
      return <Fragment key={key}>{toggle}<AssistantMessageView msg={display}
        turnKey={process?.key ?? String(key)}
        isLast={index === messages.length - 1 || index === current.assistant} busy={executing} lastIdx={messages.length - 1}
        isLastInTurn={ends[index]} copyText={() => {
          return Promise.resolve(messages.slice(assistantTurnRange(messages, index).start, index + 1)
            .filter(message => message.role === 'assistant').map(message => messageFullText(message, t)).join('\n\n'));
}} fileChanges={fileChanges.get(index)} artifacts={artifacts.get(index) ?? []} webSources={turnWebSources.get(index)} sessionId={sessionId} cwd={cwd} searchRef={ref}
        timeLabel={formatMsgTime(msg.ts)} search="" isActiveSearchMatch={false} pollGroups={polls} toolRuns={toolRuns} stepsAway={view === 'words'} saidInTurn={process?.said} /></Fragment>;
    })}
    {executing && <BrowseActivityStatus state={activity} startedAt={current.startedAt} />}
    {host && createPortal(<TurnNavRail items={turns} activeIndex={active} streaming={executing}
      onNavigate={index => {
        const el = viewport(); const node = refs.current[index];
        if (el && node) el.scrollTo({ top: el.scrollTop + node.getBoundingClientRect().top - el.getBoundingClientRect().top - 20 });
      }} onHistory={() => {}} />, host)}
  </>;
}

/** A single archived user turn may itself contain thousands of tools. */
function HistoricalTurnView({ turn, compact, sessionId, cwd, search, viewport, onBeforeRead, onEdges }: {
  turn: TranscriptTurn; compact: boolean; sessionId: string | null; cwd: string; search: string;
  viewport: () => HTMLElement | null; onBeforeRead: () => void;
  onEdges: (before: boolean, after: boolean) => void;
}) {
  const t = useT();
  const all = useMemo(() => segmentMessages(historyMessages(turn)), [turn]);
  const webSources = useMemo(() => webSourcesByTurnEnd(all).get(all.length - 1), [all]);
  const detailed = useProcessDetail() === 'detailed';
  const [chosenOpen, setChosenOpen] = useState<boolean>();
  const processOpen = chosenOpen ?? detailed;
  const process = useMemo(() => turnProcesses(all).get(all.length - 1), [all]);
  const hasRow = Boolean(process && hasProcessRow(process) && !search.trim());
  const view = process && hasRow ? processView(process, processOpen) : 'all';
  const folded = view === 'answer';
  const isCard = useIsToolCard(sessionId);
  // Rounds of steps alone draw nothing while the steps are away.
  const messages = useMemo(() => view === 'words' ? all.filter((message, index) => index === all.length - 1 || speaks(message, isCard)) : all,
    [all, view, isCard]);
  // A place counts through the messages of one view, and means nothing in another.
  const [place, setPlace] = useState<{ view: ProcessView; start: number } | null>(null);
  const start = place?.view === view ? place.start : null;
  const limits = timelineLimits(compact);
  const range = boundedTimelineRange(messages, limits.mounted, start, limits.pageBytes);
  const polls = useMemo(() => groupEmptyPolls(search.trim() ? [] : messages.slice(range.start, range.end)),
    [messages, range.start, range.end, search]);
  const toolRuns = useMemo(() => {
    if (search.trim()) return NO_RUNS;
    const mounted = messages.slice(range.start, range.end);
    const cuts = new Set<number>();
    if (range.start > 0) cuts.add(0);
    if (range.end < messages.length) cuts.add(mounted.length);
    return groupToolRuns(mounted, tool => skippedStep(tool, polls), cuts);
  }, [messages, range.start, range.end, search, polls]);
  const root = useRef<HTMLDivElement>(null);
  const ignoreUntil = useRef(0);
  const anchor = useRef<{ index: number; top: number; before: boolean } | null>(null);
  function move(direction: number, automatic = false) {
    if (folded) return;
    if ((direction < 0 && range.start === 0) || (direction > 0 && range.end === messages.length)) return;
    if (automatic && performance.now() < ignoreUntil.current) return;
    const el = viewport(); const node = root.current;
    if (!el || !node) return;
    const rect = el.getBoundingClientRect(); const body = node.getBoundingClientRect();
    // Work at this turn's own edges, including when another turn/live suffix
    // follows it in the shared scroller. Do not skip an undisplayed step page.
    if (automatic && (direction < 0 ? body.top < rect.top - 120 || body.top > rect.bottom
      : body.bottom > rect.bottom + 160 || body.bottom < rect.top)) return;
    const visible = Array.from(node.querySelectorAll<HTMLElement>('[data-history-segment]'))
      .filter(item => item.getBoundingClientRect().bottom > rect.top && item.getBoundingClientRect().top < rect.bottom);
    const keep = direction < 0 ? visible[0] : visible[visible.length - 1];
    anchor.current = keep ? { index: Number(keep.dataset.historySegment), top: keep.getBoundingClientRect().top, before: direction < 0 } : null;
    onBeforeRead(); ignoreUntil.current = performance.now() + 500;
    setPlace({ view, start: adjacentTimelineStart(messages, range, direction, limits.mounted, limits.pageBytes, 0, automatic) });
  }
  const moveRef = useRef(move); moveRef.current = move;
  useLayoutEffect(() => {
    onEdges(!folded && range.start > 0, !folded && range.end < messages.length);
    const el = viewport(); const saved = anchor.current; const node = root.current;
    if (el && saved && node) {
      const keep = node.querySelector<HTMLElement>(`[data-history-segment="${saved.index}"]`);
      el.scrollTop += keep ? keep.getBoundingClientRect().top - saved.top
        : (saved.before ? node.getBoundingClientRect().bottom - el.getBoundingClientRect().bottom
          : node.getBoundingClientRect().top - el.getBoundingClientRect().top);
      anchor.current = null;
    }
  }, [range.start, range.end, messages.length, folded]);
  useEffect(() => {
    const el = viewport(); if (!el) return;
    let top = el.scrollTop; let touch: number | null = null;
    const scroll = () => { const delta = el.scrollTop - top; top = el.scrollTop; if (delta) moveRef.current(delta, true); };
    const wheel = (event: WheelEvent) => moveRef.current(event.deltaY, true);
    const touchStart = (event: TouchEvent) => { touch = event.touches[0]?.clientY ?? null; };
    const touchMove = (event: TouchEvent) => {
      const y = event.touches[0]?.clientY;
      if (y != null && touch != null && Math.abs(y - touch) > 8) moveRef.current(touch - y, true);
      touch = y ?? null;
    };
    el.addEventListener('scroll', scroll, { passive: true }); el.addEventListener('wheel', wheel, { passive: true });
    el.addEventListener('touchstart', touchStart, { passive: true }); el.addEventListener('touchmove', touchMove, { passive: true });
    return () => { el.removeEventListener('scroll', scroll); el.removeEventListener('wheel', wheel);
      el.removeEventListener('touchstart', touchStart); el.removeEventListener('touchmove', touchMove); onEdges(false, false); };
  }, []);
  return <div ref={root}>
    <UserMessageView msg={messages[0]} timeLabel={formatMsgTime(messages[0].ts)} search={search} isActiveSearchMatch={false} />
    {process && hasRow && <TurnProcessToggle process={process} expanded={view === 'all'}
      onToggle={() => setChosenOpen(!processOpen)} />}
    {folded && process ? <>
      <AssistantMessageView msg={{ ...all[process.last], parts: process.finalParts }} isLast={false} busy={false} lastIdx={-1}
        turnKey={`history-${turn.turn_id}`}
        isLastInTurn={true} copyText={() => Promise.resolve(messageFullText(historyMessages(turn)[1], t))}
fileChanges={turn.file_changes} artifacts={[]} webSources={webSources} sessionId={sessionId} cwd={cwd} timeLabel={formatMsgTime(all[process.last].ts)} search={search} isActiveSearchMatch={false} />
    </> : messages.slice(range.start, range.end).map((msg, offset) => <div key={range.start + offset} data-history-segment={range.start + offset}>
      {msg.role === 'user'
        ? null
        : <AssistantMessageView msg={msg} isLast={false} busy={false} lastIdx={-1}
            turnKey={`history-${turn.turn_id}`} pollGroups={polls}
            isLastInTurn={range.start + offset === messages.length - 1}
            copyText={() => Promise.resolve(messageFullText(historyMessages(turn)[1], t))}
fileChanges={turn.file_changes} artifacts={[]} webSources={webSources} sessionId={sessionId} cwd={cwd} timeLabel={formatMsgTime(msg.ts)} search={search} isActiveSearchMatch={false} toolRuns={toolRuns} stepsAway={view === 'words'} saidInTurn={process?.said} />}
    </div>)}
    <SessionTurnTail turn={turn} sessionId={sessionId} />
  </div>;
}

/** The one row a turn's work takes until it is opened. */
function TurnProcessToggle({ process, expanded, onToggle }: {
  process: TurnProcess; expanded: boolean; onToggle: () => void;
}) {
  const { t, lang } = useSettings();
  const since = process.running ? process.startedAt : undefined;
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (since == null) return;
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [since]);
  const steps = process.tools > 0 && t(process.tools === 1 ? 'chat.stepCount.one' : 'chat.stepCount.many', { n: process.tools });
  const seconds = since == null ? 0 : Math.max(0, Math.floor((now - since) / 1000));
  const time = seconds ? formatTurnTime(seconds * 1000, lang)
    : !process.running && process.duration != null ? formatTurnTime(process.duration, lang) : undefined;
  // With its answer below it, how it went is enough; the count is in the tip.
  const label = process.foldable ? [time ? t('chat.processDoneIn', { duration: time }) : t('chat.processDone')]
    : process.running ? [t('chat.processRunning'), time, steps]
    : [t(process.stopped ? 'chat.processStopped' : 'chat.processSteps'), time, steps];
  return <button type="button" class="turn-process-toggle" aria-expanded={expanded} onClick={onToggle}>
    <span class="turn-process-duration" title={t('chat.processSummary', { steps: process.steps, tools: process.tools })}>
      {label.filter(Boolean).join(' · ')}
    </span>
    {process.failed > 0 && <span class="turn-process-failed">{t(
      process.failed === 1 ? 'chat.stepsFailed.one' : 'chat.stepsFailed.many', { n: process.failed },
    )}</span>}
    <span class="turn-process-chevron"><ChevronDown /></span>
  </button>;
}

function AssistantMessageView({
  msg,
  turnKey,
  isLast,
  busy,
  isLastInTurn,
  copyText,
  artifacts: legacyArtifacts,
  fileChanges,
  webSources,
  sessionId,
  cwd,
  searchRef,
  timeLabel,
  search,
  isActiveSearchMatch,
  pollGroups,
  toolRuns = NO_RUNS,
  stepsAway = false,
  saidInTurn = false,
}: {
  msg: Message;
  turnKey: string;
  isLast: boolean;
  busy: boolean;
  lastIdx: number;
  isLastInTurn: boolean;
  copyText: () => Promise<string>;
  artifacts: TurnArtifact[];
  fileChanges?: TurnFiles;
  webSources?: WebSource[];
  sessionId: string | null;
  /** The working directory the turn ran in; relative artifacts resolve against it. */
  cwd: string;
  searchRef?: (el: HTMLElement | null) => void;
  timeLabel?: string;
  search: string;
  isActiveSearchMatch: boolean;
  pollGroups?: PollGroups;
  /** Steps drawn together under one line, across the messages around this one. */
  toolRuns?: ToolRuns;
  /** The steps are behind the turn's row. */
  stepsAway?: boolean;
  /** Whether anything was said in the turn, here or in an earlier message. */
  saidInTurn?: boolean;
}) {
  const t = useT();
  const text = messageText(msg);
  const isError = msg.parts.some(part => part.kind === 'notice' && part.tone === 'error');
  const streaming = isLast && busy;
  const artifacts = isLastInTurn && !streaming ? recordedArtifacts(fileChanges, legacyArtifacts) : [];
  const filesNote = !isLastInTurn || streaming ? null
    : fileChanges?.status === 'unavailable' ? t('chat.filesUnavailable')
    : fileChanges?.status === 'summarized' ? t('chat.filesSummarized', {
      count: fileChanges.count, added: fileChanges.additions, removed: fileChanges.deletions, binary: fileChanges.binary,
    })
    : null;
  const sources = isLastInTurn && !streaming && webSources
    ? visibleWebSources(webSources, text)
    : [];
  // 三点 loading 覆盖整个回合：思考（无可见输出）和文本输出阶段都显示，
  // 直到回合结束（busy 变 false）才消失。不再使用闪烁光标。
  // 终条且简短（无工具、单行）时，去掉多余 of "时间线末端"橙点，只留一个起始点。
  const terse =
    isLast && !streaming && !messageHasTools(msg) && !text.includes('\n');
  const dotClass = isError ? 'dot-error' : 'dot-brand';
  const cls =
    'timeline-message ' +
    dotClass +
    (isLast ? ' is-last' : '') +
    (terse ? ' is-terse' : '') +
    (isActiveSearchMatch ? ' is-active-search-match' : '');

  // Copy button: only shown on the last assistant message in a turn.
  // Copies the entire turn's text (all assistant messages in this turn joined).
  const [copied, setCopied] = useState(false);
  const [copyError, setCopyError] = useState(false);

  function handleCopy() {
    setCopyError(false);
    if (!navigator.clipboard) {
      // Plain http from another device: no clipboard API, only the older copy.
      void copyText().then(copyToClipboard).then(done => {
        if (!done) { setCopyError(true); return; }
        setCopied(true);
        setTimeout(() => setCopied(false), 2000);
      }).catch(() => setCopyError(true));
      return;
    }
    // ClipboardItem promises preserve Safari's user activation across disk reads.
    const text = copyText();
    const write = typeof ClipboardItem !== 'undefined' && navigator.clipboard.write
      ? navigator.clipboard.write([new ClipboardItem({ 'text/plain': text.then(value => new Blob([value], { type: 'text/plain' })) })])
      : text.then(value => navigator.clipboard.writeText(value));
    write.then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    }).catch(() => setCopyError(true));
  }

  const groups = pollGroups ?? groupEmptyPolls(search.trim() ? [] : [msg]);
  const isCard = useIsToolCard(sessionId);
  // Never behind a row: a step waiting for the person, and a plugin card, which
  // is content. A waiting poll may be represented by its first (completed) call.
  const pinned = (tool: ToolRow) => {
    const polls = groups.byFirst.get(tool);
    return (polls ? polls[polls.length - 1] : tool).status === 'waiting_approval' || isCard(tool.name);
  };
  const renderedParts = renderAssistantParts(msg.parts, search, groups, sessionId, toolRuns, turnKey,
    stepsAway, pinned);
  // A turn can end in a segment that draws nothing itself: its steps are under
  // an earlier run, or behind the turn's row with what was said above them. Keep
  // the whole-turn copy action for what is on the page.
  const groupedTail = isLastInTurn && (stepsAway ? saidInTurn : msg.parts.some(part => part.kind === 'tool'
    && (groups.hidden.has(part.tool) || toolRuns.hidden.has(part.tool))));
  const copyBtn = isLastInTurn && !streaming && (renderedParts.length > 0 || groupedTail) ? (
    <button
      class={'msg-copy-btn' + (copied ? ' copied' : '')}
      onClick={handleCopy}
      title={copied ? t('copy.copied') : t('copy.copy')}
      aria-label={copied ? t('copy.copied') : t('copy.copy')}
    >
      {copied ? (
        <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
          <path d="M3.5 8.5 6.5 11.5 12.5 4.5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
      ) : (
        <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
          <rect x="5" y="5" width="8.5" height="8.5" rx="1.5" stroke="currentColor" stroke-width="1.2" />
          <path d="M2.5 10.5V3.5A1.5 1.5 0 0 1 4 2h7" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
        </svg>
      )}
    </button>
  ) : null;

  const showTimestamp = Boolean(timeLabel) && shouldShowAssistantTimestamp(isLastInTurn, streaming, text, isError);

  const diagnostics = isLastInTurn && !streaming ? msg.retryDiagnostics : undefined;
  const recap = isLastInTurn && !streaming ? msg.recap : undefined;
  // A turn with nothing to show yet has its status above the composer.
  if (!renderedParts.length && !copyBtn && !showTimestamp && !filesNote && artifacts.length === 0
    && !sources.length && !diagnostics?.length && !recap) return null;

  return (
    <div class={cls} ref={searchRef}>
      {copyError && <div role="alert">{t('copy.failed')}</div>}
      {renderedParts}
      {sources.length > 0 && (
        <section class="web-sources" aria-label={t('chat.webSources')}>
          <div class="web-sources-heading">{t('chat.webSources')}</div>
          <ul>
            {sources.map(({ url, title }) => (
              <li key={url}><a href={url} target="_blank" rel="noopener noreferrer">{title || new URL(url).host}</a></li>
            ))}
          </ul>
        </section>
      )}
      {filesNote && <div class="tool-progress">{filesNote}</div>}
      {isLastInTurn && !streaming && artifacts.length > 0 && (
        <TurnArtifactsCard artifacts={artifacts} sessionId={sessionId} cwd={cwd} />
      )}
      {diagnostics?.length ? (
        <details class="provider-diagnostics">
          <summary>{t('chat.requestDiagnostics')}</summary>
          <pre>{diagnostics.join('\n')}</pre>
        </details>
      ) : null}
      {(copyBtn || showTimestamp) && (
        <div class="msg-actions msg-actions-left">
          {copyBtn}
          {/* One timestamp per user turn: intermediate assistant/tool rounds share
              the turn's persisted timestamp but must not repeat it in the timeline. */}
          {showTimestamp && <div class="msg-time">{timeLabel}</div>}
        </div>
      )}
      {recap && (
        <div class="turn-recap" role="status">
          <span class="turn-recap-label">{t('chat.turnRecap')}</span>{' · '}{recap}
        </div>
      )}
    </div>
  );
}

function renderAssistantParts(parts: MsgPart[], search: string, pollGroups: PollGroups, sessionId: string | null,
  toolRuns: ToolRuns, turnKey: string, bare: boolean, pinned: (tool: ToolRow) => boolean): VNode[] {
  const out: VNode[] = [];
  let i = 0;
  while (i < parts.length) {
    const p = parts[i];
    if (p.kind === 'tool') {
      const groupKey = i;
      const runs: VNode[] = [];
      const row = (tool: ToolRow) => (
        <SessionToolCard key={tool.id} sessionId={sessionId} tool={tool}>
          <ToolRowView tool={tool} polls={pollGroups.byFirst.get(tool)} sessionId={sessionId} search={search} />
        </SessionToolCard>
      );
      while (i < parts.length) {
        const q = parts[i];
        if (q.kind !== 'tool') break;
        i++;
        const tool = q.tool;
        if (skippedStep(tool, pollGroups) || toolRuns.hidden.has(tool)) continue;
        const run = toolRuns.byFirst.get(tool) ?? [tool];
        const visible = bare ? run.filter(pinned) : run;
        if (visible.length) runs.push(<ToolRun key={tool.id} tools={visible} bare={bare} pinned={pinned}
          sessionId={sessionId} turnKey={turnKey} row={row} />);
      }
      if (runs.length) out.push(<div class="tool-list" key={JSON.stringify([sessionId, turnKey, groupKey])}>{runs}</div>);
    } else if (p.kind === 'notice') {
      out.push(
        <Notice class={p.tone === 'error' ? 'msg-notice error-message-content' : 'msg-notice'} tone={p.tone ?? 'info'} key={`nt-${i}`}>
          {highlightText(p.text, search)}
        </Notice>,
      );
      i++;
    } else if (p.kind === 'rate_limited') {
      out.push(
        <Notice tone="warning" class="rate-limited-notice" key={`rl-${i}`}>{highlightText(p.text, search)}</Notice>,
      );
      i++;
    } else {
      if (p.text.trim()) out.push(<Markdown key={`tx-${i}`} content={p.text} search={search} sessionId={sessionId} />);
      i++;
    }
  }
  return out;
}

function highlightText(text: string, search: string) {
  if (!search.trim()) return text;
  const searchLower = search.toLowerCase();
  const index = text.toLowerCase().indexOf(searchLower);
  if (index === -1) return text;
  
  const parts: (string | VNode)[] = [];
  let lastIndex = 0;
  let idx = index;
  let key = 0;
  while (idx !== -1) {
    if (idx > lastIndex) {
      parts.push(text.substring(lastIndex, idx));
    }
    parts.push(
      <mark key={key++} class="msg-search-highlight">
        {text.substring(idx, idx + search.length)}
      </mark>
    );
    lastIndex = idx + search.length;
    idx = text.toLowerCase().indexOf(searchLower, lastIndex);
  }
  if (lastIndex < text.length) {
    parts.push(text.substring(lastIndex));
  }
  return parts;
}

function UserMessageView({
  msg,
  searchRef,
  timeLabel,
  search,
  isActiveSearchMatch,
  steerPending,
  onSpec,
  specDisabled,
  onEdit,
}: {
  msg: Message;
  searchRef?: (el: HTMLElement | null) => void;
  timeLabel?: string;
  search: string;
  isActiveSearchMatch: boolean;
  steerPending?: boolean;
  onSpec?:()=>void;
  specDisabled?:boolean;
  onEdit?:()=>void;
}) {
  const t = useT();
  // 技能/文档型消息默认折叠为一行徽章，点击展开查看原文。
  const text = displayImageMarkers(messageText(msg), msg.images);
  const skillTitle = detectSkillContent(text);
  const [expanded, setExpanded] = useState(false);
  const [copied, setCopied] = useState(false);

  function handleCopy() {
    void copyToClipboard(text).then(done => {
      if (!done) { showToast(t('code.copyFailed'), 'error'); return; }
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    });
  }

  const images = <MessageImages images={msg.images} />;

  const copyBtn = (
    <button
      class={'msg-copy-btn' + (copied ? ' copied' : '')}
      onClick={handleCopy}
      title={copied ? t('copy.copied') : t('copy.copy')}
      aria-label={copied ? t('copy.copied') : t('copy.copy')}
    >
      {copied ? (
        <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
          <path d="M3.5 8.5 6.5 11.5 12.5 4.5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
      ) : (
        <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
          <rect x="5" y="5" width="8.5" height="8.5" rx="1.5" stroke="currentColor" stroke-width="1.2" />
          <path d="M2.5 10.5V3.5A1.5 1.5 0 0 1 4 2h7" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
        </svg>
      )}
    </button>
  );

  const specButton=onSpec&&<button type="button" class={'msg-copy-btn'+(msg.specPinned?' spec-pinned':'')} disabled={specDisabled} aria-pressed={Boolean(msg.specPinned)} onClick={onSpec} title={specDisabled?t('spec.running'):!msg.sourceSeq?t('spec.manage'):t(msg.specPinned?'spec.unpin':'spec.pin')} aria-label={t(msg.specPinned?'spec.unpin':'spec.pin')}>
    <svg width="14" height="14" viewBox="0 0 16 16" fill={msg.specPinned?'currentColor':'none'} aria-hidden="true"><path d="m5 2 6 0-1 4 3 3H9v4l-1 2-1-2V9H3l3-3Z" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round"/></svg>
  </button>;
  const editBtn = onEdit && <button type="button" class="msg-copy-btn" onClick={onEdit}
    title={t('chat.editMessageHint')} aria-label={t('chat.editMessage')}>
    <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="m10 2 4 4-8 8H2v-4Z M8 4l4 4" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round"/></svg>
  </button>;
  const wrapperClass = 'user-message-wrapper'
    + (isActiveSearchMatch ? ' is-active-search-match' : '')
    + (steerPending ? ' steer-pending' : '');
  // A steer accepted mid-turn stays badged until the runtime folds it into the
  // turn (the fold ack drops it from pendingSteers) — so the user can see, on
  // their own message, exactly when it goes from "queued" to applied.
  const steerBadge = steerPending && (
    <div class="steer-pending-badge" role="status">{t('chat.steerBadge')}</div>
  );

  if (skillTitle && !expanded) {
    return (
      <div class={wrapperClass} ref={searchRef}>
        {images}
        {msg.retainedHistory && <div class="retained-history-badge">{t('chat.retainedHistory')}</div>}
        <button
          class="skill-badge"
          onClick={() => setExpanded(true)}
          title={t('chat.skillExpand')}
        >
          <span class="skill-badge-icon" aria-hidden="true">⚡</span>
          <span class="skill-badge-label">{skillTitle}</span>
          <span class="skill-badge-hint">{t('chat.skillExpand')}</span>
        </button>
        {steerBadge}
        <div class="msg-actions">
          {timeLabel && <div class="msg-time msg-time-user" title={timeLabel}>{formatMsgTime(msg.ts, true) || timeLabel}</div>}
          {copyBtn}{editBtn}{specButton}
        </div>
      </div>
    );
  }

  return (
    <div class={wrapperClass} ref={searchRef}>
      {msg.retainedHistory && <div class="retained-history-badge">{t('chat.retainedHistory')}</div>}
      <div class={'user-message-bubble' + (skillTitle ? ' is-markdown' : '')}>
        {images}
        {skillTitle && (
          <button class="skill-collapse" onClick={() => setExpanded(false)}>
            {t('chat.skillCollapse')}
          </button>
        )}
        {/* 技能/文档型内容本就是 markdown（注入的 SKILL.md），渲染它；
            普通用户消息保持逐字纯文本（不把用户输入当 markdown 解析）。 */}
        {skillTitle ? <Markdown content={text} search={search} /> : highlightText(text, search)}
      </div>
      <div class="msg-actions">
        {timeLabel && <div class="msg-time msg-time-user" title={timeLabel}>{formatMsgTime(msg.ts, true) || timeLabel}</div>}
        {copyBtn}{editBtn}{specButton}
      </div>
      {steerBadge}
    </div>
  );
}

/** Everyday steps say what they do; every other tool keeps its own name. */
const STEP_LABELS: Record<string, MsgKey | undefined> = {
  read_file: 'step.read', read_symbol: 'step.read', list_symbols: 'step.read',
  grep: 'step.search', glob: 'step.search', find_references: 'step.search',
  edit_file: 'step.edit', search_replace: 'step.edit', parallel_edit_files: 'step.edit', apply_patch: 'step.edit',
  write_file: 'step.write', create_file: 'step.write',
  bash: 'step.run', powershell: 'step.run',
  web_fetch: 'step.fetch', web_search: 'step.webSearch',
  list_directory: 'step.list',
};

// Status glyph: a check when done, a cross on error, otherwise a spinner that
// animates while the call is pending / awaiting approval.
function ToolStatusIcon({ cls }: { cls: string }) {
  const spin = cls === 'pending' || cls === 'waiting';
  return (
    <svg
      class={'tool-status-icon' + (spin ? ' spin' : '')}
      width="12"
      height="12"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.6"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      {cls === 'success' || cls === 'neutral' ? (
        <path d="M3.5 8.5 6.5 11.5 12.5 4.5" />
      ) : cls === 'error' ? (
        <path d="M4 4l8 8M12 4l-8 8" />
      ) : cls === 'background' ? (
        <><circle cx="8" cy="8" r="5.5" /><path d="M8 4.5V8l2.5 1.5" /></>
      ) : cls === 'warning' ? (
        <path d="M8 2.5 14 13H2L8 2.5ZM8 6v3.5M8 11.5h.01" />
      ) : (
        <path d="M8 2.5a5.5 5.5 0 1 1-5.18 3.65" />
      )}
    </svg>
  );
}

/** The line above the composer names the work: the command itself, else the kind of step. */
function runningLabel(tool: ToolRow, t: ReturnType<typeof useT>): string {
  const label = STEP_LABELS[tool.name];
  const detail = tool.detail ?? formatToolDetail(tool.name, tool.args);
  if (label === 'step.run' && detail) return t('chat.runningTool', { name: abbreviateArgs(detail.split('\n')[0]) });
  return label ? t('chat.runningStep', { step: t(label) }) : t('chat.runningTool', { name: displayToolName(tool.name) });
}

/** Not a step of its own: a plan shown by the composer, or a poll drawn by another row. */
function skippedStep(tool: ToolRow, polls: PollGroups): boolean {
  return !shouldShowToolRow(tool) || polls.hidden.has(tool);
}

function ToolRowView({ tool: original, polls, sessionId, search }: {
  tool: ToolRow; polls?: ToolRow[]; sessionId: string | null; search: string;
}) {
  const t = useT();
  const stepName = (name: string) => {
    const label = STEP_LABELS[name];
    return label ? t(label) : displayToolName(name);
  };
  const calls = polls ?? [original];
  const tool = calls[calls.length - 1];
  const background = backgroundPresentation(tool);
  const [expanded, setExpanded] = useState(false);

  // Successful TodoWrite calls are represented by the persistent composer
  // panel. Keep failures in the transcript so malformed plans remain visible.
  let annotation: { cls: string; label: string } | null = null;
  if (tool.status === 'waiting_approval') {
    annotation = { cls: 'waiting', label: t('tool.waiting') };
  } else if (tool.status === 'pending') {
    annotation = { cls: 'pending', label: t('tool.running') };
  } else if (tool.status === 'done') {
    // 统一用状态词「完成」，不再显示耗时——否则实时执行时右侧是耗时（0.00s），
    // 刷新后历史快照不带 duration_ms 又变「完成」，两处不一致。
    annotation = { cls: 'success', label: t('tool.done') };
  } else if (tool.status === 'error') {
    annotation = { cls: 'error', label: t('tool.failed') };
  } else if (tool.status === 'incomplete') {
    annotation = { cls: 'warning', label: t('tool.incomplete') };
  }

  if (background) annotation = { cls: background.cls, label: t(background.label, background.params) };
  const imageCount = calls.reduce((count, call) => count + (call.images?.length ?? 0), 0);
  // Like the TUI's `(+N -M)` after the file: only an edit, only when it landed.
  const diffStats = tool.name === 'edit_file' && tool.status === 'done' ? tool.diffStats : undefined;
  const hasDetail = calls.some(call => Boolean(call.args || call.output || call.images?.length));

  return (
    <div class="tool-body">
      <button type="button" class="tool-header" aria-expanded={expanded} onClick={() => setExpanded((e) => !e)}>
        <ToolTypeIcon name={tool.name} />
        <span class="tool-name" title={tool.intent || undefined}>
          {background?.title ? t(background.title) : tool.intent ?? stepName(tool.name)}
        </span>
        <span class="tool-name-secondary">
          {abbreviateArgs(
            background?.detail
              // With a reason as the heading the row must still say what it acted
              // on: the TUI puts the call itself on the line beneath the reason.
              ?? (tool.intent
                ? `${stepName(tool.name)} ${tool.detail ?? formatToolDetail(tool.name, tool.args)}`.trim()
                : tool.detail ?? formatToolDetail(tool.name, tool.args)),
          )}
        </span>
        {calls.length > 1 && <span class="tool-poll-count">{t('tool.pollCount', { n: calls.length })}</span>}
        {imageCount > 0 && <span class="tool-poll-count">{t('tool.images', { n: imageCount })}</span>}
        {diffStats && (
          <span class="tool-diff-stats" title={diffStats.partial ? t('tool.diffStatsPartial') : undefined}>
            <span class="turn-artifact-added">+{diffStats.additions}</span>
            <span class="turn-artifact-removed">-{diffStats.deletions}</span>
            {diffStats.partial && '…'}
          </span>
        )}
        {annotation && (
          <span class={'tool-annotation ' + annotation.cls}>
            <ToolStatusIcon cls={annotation.cls} />
            {annotation.label}
          </span>
        )}
        {hasDetail && (
          <span class={'tool-chevron' + (expanded ? ' expanded' : '')}><ChevronDown /></span>
        )}
      </button>
      {tool.status === 'pending' && tool.progress && (
        <div class="tool-progress" title={tool.progress}>{tool.progress}</div>
      )}
      {expanded && hasDetail && (
        <div class="tool-body-grid">
          {calls.flatMap((call, index) => [
            calls.length > 1 && <div key={`${call.id}-attempt`} class="tool-poll-attempt">{t('tool.pollAttempt', { n: index + 1 })}</div>,
            call.args && (
              <div key={`${call.id}-args`} class="tool-body-row">
                <div class="tool-body-row-label">{t('tool.args')}</div>
                <div class="tool-body-row-content">{call.name === 'bash' && formatToolDetail(call.name, call.args) || call.args}</div>
              </div>
            ),
            call.output && (
              <div key={`${call.id}-output`} class="tool-body-row">
                <div class="tool-body-row-label">{t(call.outputIsSummary ? 'tool.outputSummary' : 'tool.output')}</div>
                <div class="tool-body-row-content">
                  {call.status === 'done' && !call.outputIsSummary && call.name.startsWith('subagent_')
                    ? <Markdown content={call.output} sessionId={sessionId} search={search} />
                    : call.output}
                </div>
              </div>
            ),
            Boolean(call.images?.length) && (
              <div key={`${call.id}-images`} class="tool-body-row">
                <div class="tool-body-row-label">{t('tool.images', { n: call.images!.length })}</div>
                <MessageImages images={call.images} />
              </div>
            ),
          ])}
        </div>
      )}
    </div>
  );
}

// Tick only this small readout, never the entire transcript.
function ConversationActivity({ label, detail, compression, hint }: {
  label: string;
  detail?: string;
  hint?: string;
  compression: { since: number; utilization?: number } | null;
}) {
  const t = useT();
  const [now, setNow] = useState(() => performance.now());
  const since = compression?.since;
  useEffect(() => {
    if (since == null) return;
    setNow(performance.now());
    const timer = window.setInterval(() => setNow(performance.now()), 1000);
    return () => window.clearInterval(timer);
  }, [since]);
  const seconds = compression ? Math.max(0, Math.floor((now - compression.since) / 1000)) : 0;
  return <><div class="conversation-activity">
    <WorkingMark />
    <span class="conversation-activity-label" role="status">{label}</span>
    {detail && <span class="conversation-activity-detail" title={detail}>{detail}</span>}
    {compression?.utilization != null && <span>{t('context.pressure', { percent: Math.round(compression.utilization * 100) })}</span>}
    {compression && <span role="timer">{Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, '0')}</span>}
  </div>
  {hint && <div class="conversation-activity-hint" role="status">{hint}</div>}</>;
}
