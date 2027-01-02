import { apiFetch, startupRead, ApiStreamInterruptedError, hasRelayPairing, UNAUTHORIZED_EVENT } from './lib/transport.ts';
import { SaidError, httpFailureText, pageText } from './lib/httpFailure.ts';
import { configRead } from './lib/configNotice.ts';

// Task 12 — API client for atomcode webui

// Read the one-time token from URL; never persist to localStorage
const token = new URLSearchParams(location.search).get('token') ?? '';

function authHeaders(): Record<string, string> {
  // X-AtomCode-Client lets the daemon tag telemetry as webui-originated
  // (resolve_client_mode → SessionMode::Webui); sent regardless of token.
  const h: Record<string, string> = { 'X-AtomCode-Client': 'webui' };
  if (token) h.Authorization = 'Bearer ' + token;
  return h;
}

// Mirrors CHAT_REQUEST_BODY_LIMIT_BYTES in the daemon. Check the serialized
// UTF-8 payload because base64, JSON escaping, and non-ASCII text affect its size.
const CHAT_REQUEST_BODY_LIMIT_BYTES = 32 * 1024 * 1024;

function encodeChatBody(body: StreamChatBody | { message: string; images?: ImageData[] }): string {
  const json = JSON.stringify(body);
  if (new Blob([json]).size > CHAT_REQUEST_BODY_LIMIT_BYTES) {
    throw new ApiCallError(httpFailureText(413), 413);
  }
  return json;
}

/** Current session token (from the page URL). */
export function getToken(): string {
  return token;
}

/**
 * The body of a response that succeeded, or an `ApiCallError` saying which
 * status it was and what the daemon said.
 *
 * A failed request used to come back as its error body cast to the success
 * type — `{error}` read as a config, a skill list, a directory listing — and
 * failed somewhere downstream with nothing naming the endpoint; an HTML error
 * page from a proxy failed as `Unexpected token '<'`.
 */
async function readJson<T>(r: Response): Promise<T> {
  if (!r.ok) throw await failure(r);
  if (r.headers.get('content-type')?.split(';')[0].trim().toLowerCase() === 'text/html') {
    throw new ApiCallError(
      pageText('net.html'), r.status, 'unexpected_html',
    );
  }
  return r.json() as Promise<T>;
}

/**
 * What a failed response said, as an error to throw.
 *
 * The daemon answers a failure as `{error, code}` on most routes and as a bare
 * JSON string on some (`/sessions/resolve/:id`'s 409 names the buckets an id is
 * duplicated across). Either way that sentence is the part a person can act
 * on, and "HTTP 409 Conflict" alone is the part they cannot. An HTML error
 * page from a proxy is not shown — only what its status means.
 */
export async function failure(r: Response): Promise<ApiCallError> {
  // Ask Root to revalidate /project immediately. A provider or another
  // endpoint refusing a request is not proof that pairing was lost.
  if (hasRelayPairing() && (r.status === 401 || r.status === 403)) {
    window.dispatchEvent(new Event(UNAUTHORIZED_EVENT));
  }
  const text = await r.text().catch(() => '');
  let said = '';
  let code: string | undefined;
  try {
    const body: unknown = JSON.parse(text);
    if (typeof body === 'string') {
      said = body;
    } else if (body && typeof body === 'object') {
      const e = body as { error?: unknown; code?: unknown };
      // Only the relay's pre-forward rejection proves a POST never reached
      // the daemon. Generic 503s and interrupted responses remain ambiguous.
      if (r.status === 503 && hasRelayPairing() && e.error && typeof e.error === 'object'
          && 'code' in e.error && (e.error.code === 'daemon_offline' || e.error.code === 'daemon_busy')) {
        return new RelayRejectedError(e.error.code);
      }
      if (typeof e.error === 'string') said = e.error;
      if (typeof e.code === 'string') code = e.code;
    }
  } catch {
    if (text && !/^\s*</.test(text)) said = text.trim().slice(0, 500);
  }
  // The daemon's sentence alone when it gave one — that is what the person
  // reads, and the model settings page shows it verbatim; the status stays on
  // `.status` for code that branches on it.
  return new ApiCallError(said || httpFailureText(r.status), r.status, code);
}

/** How a compaction ended, on the live stream. `result` is only for one someone asked for. */
export interface CompactEnding {
  stopped?: boolean;
  diagnostic?: string;
  result?: { kind: 'nothing' } | { kind: 'done'; removed: number; before: number; after: number } | { kind: 'interrupted' };
}

export type SSEEvent =
  | { type: 'context_compacting'; active: boolean; elapsed_ms?: number; utilization?: number } & CompactEnding
  | { type: 'context_summary'; count: number; record: boolean }
  | { type: 'runtime_info'; provider: string; model: string }
  | { type: 'turn_started' }
  /** The message was stopped before the model could have it; `done` follows. */
  | { type: 'input_withdrawn' }
  | { type: 'session_assigned'; session_id: string }
  | { type: 'text'; content: string }
  | { type: 'reasoning'; content: string }
  | { type: 'tool_start'; id: string; name: string; arguments: unknown }
  | { type: 'tool_output'; chunk: string }
  | { type: 'tool_progress'; id: string; progress: string }
  | { type: 'tool_result'; id: string; name: string; output: string; success: boolean; duration_ms: number; images?: ImageData[]; diff_stats?: DiffStats }
  | { type: 'tokens'; prompt: number; completion: number; total: number }
  | { type: 'permission_resolved'; call_id: string; approval_id: string }
  | { type: 'permission_request'; session_id: string; approval_id?: string; tool_name: string; reason: string; call_id: string; arguments: unknown; allow_all_bash?: boolean; once?: boolean; can_edit_command?: boolean; project_rule?: { rule: string; file: string } }
  | UserInputRequestEvent
  | { type: 'user_input_resolved'; request_id: number }
  | { type: 'done'; tokens: unknown; tool_calls: unknown; session_id: string; stats?: TurnStats; stop_reason?: string; message?: string }
  | { type: 'stopped' }
  | { type: 'error'; message: string }
  | { type: 'warning'; message: string }
  | { type: 'provider_retry'; message: string }
  | { type: 'persistence_warning'; message: string }
  | { type: 'rate_limited'; reset_at_display: string; reset_label: string; secs_until_reset: number | null; auto_resuming: boolean; server_message?: string | null }
  | PolicyInterventionEvent
  // Artifact events: the daemon's ArtifactDetector strips fenced code blocks from
  // TextDelta and emits them as separate artifact_start / artifact_content / artifact_end
  // events (see ArtifactDetector in crates/atomcode-daemon/src/lib.rs). Without handling
  // these, code block content is silently lost in the WebUI while the TUI sees it fine.
  | { type: 'artifact_start'; id: string; artifact_type: string; language?: string | null; title?: string | null }
  | { type: 'artifact_content'; id: string; content: string }
  | { type: 'artifact_end'; id: string }
  | { type: 'command_output'; text: string };

export interface QuotaWindow {
  window_hours: number;
  remaining_percent: number;
  quota_exhausted: boolean;
  next_reset_display?: string | null;
  reset_label?: string | null;
  seconds_until_reset: number;
}

export async function getCodingPlanQuota(signal: AbortSignal) {
  const response = await startupRead('/codingplan/usage/summary', { headers: authHeaders(), signal });
  const summary = await readJson<{
    available: boolean;
    plan?: { name: string } | null;
    primary_window?: QuotaWindow | null;
    windows: QuotaWindow[];
  }>(response);
  if (!summary?.available) return { windows: [], plan: undefined };
  // Older plans expose a token window only through primary_window.
  const windows = summary.windows?.filter(w => w?.window_hours > 0) ?? [];
  if (!windows.length && summary.primary_window) windows.push(summary.primary_window);
  const valid = windows.filter(w => Number.isFinite(w.window_hours) && w.window_hours > 0
    && Number.isFinite(w.remaining_percent) && w.remaining_percent >= 0 && w.remaining_percent <= 100)
    .map(w => w.quota_exhausted ? { ...w, remaining_percent: 0 } : w)
    .sort((a, b) => a.remaining_percent - b.remaining_percent);
  return { windows: valid, plan: summary.plan?.name?.trim() };
}

export interface ModelInfo {
  model_card_id?: string | null;
  model_card_status?: 'available' | 'no_public_data' | 'unverified';
  context_window?: number;
  supports_vision?: boolean | null;
  provider: string;
  /** The account it hangs off and what to call it. Absent from older daemons. */
  account?: string;
  account_label?: string;
  /** The name the person gave it, when it has one. */
  display_name?: string;
  model: string;
  provider_type: string;
  is_default: boolean;
  /** Whether this concrete model endpoint accepts `reasoning_effort`.
   *  The effort selector is shown only when true. */
  effort_applicable: boolean;
  /** Current effort: 'low' | 'medium' | 'high' | 'max' | null (model default). */
  reasoning_effort: string | null;
  /** The effort LEVELS this endpoint exposes (subset of low/medium/high/max,
   *  canonical order). The selector shows only these; an unrestricted endpoint
   *  lists all four (never empty). */
  effort_levels: string[];
}

export async function getModels(): Promise<ModelInfo[]> {
  const r = await apiFetch('/models', { headers: authHeaders() });
  const body: unknown = await readJson(r);
  if (!Array.isArray(body)) throw new SaidError(pageText('net.invalid'));
  return body as ModelInfo[];
}

/** A base64-encoded image attachment (no data-URL prefix). */
export interface ImageData {
  media_type: string;
  data: string;
  missing?: boolean;
}

export interface StreamChatBody {
  message: string;
  session_id?: string;
  request_id?: string;
  working_dir?: string;
  provider?: string;
  images?: ImageData[];
  approval_mode?: ApprovalMode;
  reasoning_effort?: string;
}

export async function stopChat(requestId: string): Promise<void> {
  const resp = await apiFetch('/chat/stop', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ session_id: requestId }),
  });
  if (!resp.ok) throw await failure(resp);
}

export async function getActiveChatSessions(signal?: AbortSignal): Promise<string[]> {
  const controller = new AbortController();
  const cancel = () => controller.abort();
  if (signal?.aborted) cancel();
  signal?.addEventListener('abort', cancel, { once: true });
  const timer = setTimeout(cancel, 8000);
  try {
    const resp = await startupRead('/chat/active', { signal: controller.signal, headers: authHeaders() });
    const body: unknown = await readJson(resp);
    if (!Array.isArray(body) || !body.every((entry) => typeof entry === 'string')) {
      throw new SaidError(pageText('net.invalid'));
    }
    return body;
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener('abort', cancel);
  }
}

/**
 * Detach a local `/chat` stream without orphaning its daemon operation.
 *
 * Session switches cannot keep consuming the old SSE response, but aborting
 * fetch alone does not prove the daemon turn stopped. Abort the local reader
 * immediately, then use the existing cancellation endpoint; callers must
 * surface rejection because the old turn may still own the runtime.
 */
export async function cancelDetachedChat(
  requestId: string,
  controller: AbortController,
): Promise<void> {
  controller.abort();
  await stopChat(requestId);
}

// Bound each event, including buffered partial events. Allow room for JSON
// envelopes and inline content such as images in live snapshots.
const SSE_EVENT_LIMIT_BYTES = 32 * 1024 * 1024;

export class SseEventTooLargeError extends SaidError {
  constructor() {
    super(pageText('net.replyTooLarge'));
    this.name = 'SseEventTooLargeError';
  }
}

/** Parse the daemon's single-data-line SSE blocks, keeping partial chunks. */
async function readEventStream<T>(
  response: Response,
  onEvent: (event: T) => void,
  options: { onActivity?: () => void; flushTrailing?: boolean; signal?: AbortSignal } = {},
): Promise<void> {
  if (!response.ok) throw await failure(response);
  const reader = response.body!.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  let bytes = 0;
  // Hold a final LF until the next byte tells us whether it is part of the
  // event or the delimiter, including when the two LFs arrive in different chunks.
  let pendingLf = false;
  const lf = Uint8Array.of(10);
  const append = (piece: Uint8Array) => {
    bytes += piece.length;
    if (bytes > SSE_EVENT_LIMIT_BYTES) throw new SseEventTooLargeError();
    buffer += decoder.decode(piece, { stream: true });
  };
  const dispatch = (block: string) => {
    const json = /(?:^|\n)data:([^\n]*)/.exec(block)?.[1].trim();
    if (!json) return;
    let event: T;
    try { event = JSON.parse(json) as T; } catch { return; }
    onEvent(event);
  };
  const dispatchBuffered = () => {
    dispatch(buffer + decoder.decode());
    buffer = '';
    bytes = 0;
  };
  try {
    for (;;) {
      const { done, value } = await reader.read().catch((error: unknown) => {
        if (options.signal?.aborted || (error instanceof Error && error.name === 'AbortError')) {
          throw error;
        }
        throw new ApiStreamInterruptedError();
      });
      if (done) break;
      options.onActivity?.();
      if (value.length === 0) continue;
      let start = 0;
      if (pendingLf) {
        pendingLf = false;
        if (value[0] === 10) {
          dispatchBuffered();
          start = 1;
        } else {
          append(lf);
        }
      }
      let newline = value.indexOf(10, start);
      while (newline !== -1) {
        if (newline === value.length - 1) {
          append(value.subarray(start, newline));
          pendingLf = true;
          start = value.length;
          break;
        }
        if (value[newline + 1] === 10) {
          append(value.subarray(start, newline));
          dispatchBuffered();
          start = newline + 2;
          newline = value.indexOf(10, start);
        } else {
          newline = value.indexOf(10, newline + 1);
        }
      }
      append(value.subarray(start));
    }
    // /chat accepts a final block without a separator. /live dispatches only
    // complete blocks before reconnecting; keep that existing distinction.
    if (pendingLf) append(lf);
    if (options.flushTrailing) dispatchBuffered();
  } finally {
    try { await reader.cancel(); } catch { /* fetch already aborted */ }
    reader.releaseLock();
  }
}

export async function streamChat(
  body: StreamChatBody,
  onEvent: (event: SSEEvent) => void,
  signal?: AbortSignal,
): Promise<void> {
  const controller = new AbortController();
  const abort = () => controller.abort(signal?.reason);
  if (signal?.aborted) abort();
  else signal?.addEventListener('abort', abort, { once: true });
  let idleTimer: ReturnType<typeof setTimeout> | undefined;
  let timedOut = false;
  // The daemon sends a keepalive every 15s, including while tools are running.
  const resetIdleTimer = () => {
    clearTimeout(idleTimer);
    idleTimer = setTimeout(() => {
      timedOut = true;
      controller.abort();
    }, 45000);
  };
  resetIdleTimer();
  let terminalSeen = false;
  // A standalone failure may close /chat with only an error. If the stream
  // continues producing output, that earlier diagnostic cannot cover a later
  // disconnect. A real done/stopped remains authoritative throughout.
  let trailingError = false;
  try {
    const resp = await apiFetch('/chat', {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        ...authHeaders(),
      },
      body: encodeChatBody(body),
      signal: controller.signal,
    });
    await readEventStream<SSEEvent>(resp, event => {
      // Preserve /chat's existing callback isolation; /live dispatch errors
      // propagate so its caller can reconnect rather than appear healthy.
      try {
        trailingError = event.type === 'error';
        if (event.type === 'done' || event.type === 'stopped') {
          terminalSeen = true;
        }
        onEvent(event);
      } catch { /* legacy /chat dispatch isolation */ }
    }, { flushTrailing: true, signal: controller.signal, onActivity: resetIdleTimer });
  } catch (error) {
    // A terminal already delivered to the UI wins over a later stream failure.
    if (timedOut && !signal?.aborted) {
      if (!terminalSeen && !trailingError) throw new ApiStreamInterruptedError();
    } else if ((!terminalSeen && !trailingError) || !(error instanceof ApiStreamInterruptedError || error instanceof SseEventTooLargeError)) {
      throw error;
    }
  } finally {
    clearTimeout(idleTimer);
    signal?.removeEventListener('abort', abort);
  }

  if (signal?.aborted) {
    const error = new Error('chat stream aborted');
    error.name = 'AbortError';
    throw error;
  }
  if (!terminalSeen && !trailingError) {
    throw new ApiStreamInterruptedError();
  }
}

export type PermissionDecision = 'allow' | 'deny' | 'always_allow' | 'allow_persist' | 'allow_all_bash' | 'allow_project' | 'edit_command';

export async function respondPermission(
  sessionId: string,
  decision: PermissionDecision,
  toolName?: string,
  callId?: string,
  approvalId?: string,
  command?: string,
): Promise<{ success: boolean }> {
  const resp = await apiFetch('/chat/permission', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      ...authHeaders(),
    },
    body: JSON.stringify({ session_id: sessionId, decision, command, tool_name: toolName, call_id: callId, approval_id: approvalId }),
  });
  // A request that did not land throws: the card must stay up to be answered
  // again, or the person thinks it was approved while the turn waits on an
  // answer nobody can give any more. `success: false` is a different thing —
  // the question is already gone (answered elsewhere, or timed out) — and is
  // returned for the caller to close on.
  return readJson<{ success: boolean; error?: string }>(resp);
}

// --- Session types ---

export interface SessionMeta {
  id: string;
  name: string;
  working_dir: string;
  created_at: number;
  updated_at: number;
  message_count: number;
  file_size?: number;
  working_directory_available?: boolean;
  scheduled?: boolean;
  /** What a runtime holding the session (another terminal, this daemon) is
   *  doing with it. Only the per-project listing reports it; absent = nobody. */
  activity?: SessionActivity;
  /** Held by the daemon's own runtime: a live page can switch to it as it is. */
  opens_in_place?: boolean;
  /** Held by the embedded terminal: a page it follows can bring it to the front. */
  in_terminal?: boolean;
  /** A turn ended and nobody has looked at the session since. */
  unread?: boolean;
}

export type SessionActivity = 'open' | 'running' | 'waiting';

export interface SessionHolder {
  activity: SessionActivity | null;
  opensInPlace: boolean;
  inTerminal: boolean;
}

export interface TeamMember {
  id: string;
  name: string;
  role: string;
  activity: SessionActivity | null;
}

export interface TeamTranscript {
  entries: { seq: number; kind: 'user' | 'peer' | 'assistant' | 'tool' | 'tool_result' | 'tool_error'; text: string }[];
  truncated: boolean;
}

function teamPath(project: string, lead: string) {
  return `/projects/${encodeURIComponent(project)}/sessions/${encodeURIComponent(lead)}/team`;
}

export async function getTeamMembers(project: string, lead: string, signal: AbortSignal): Promise<TeamMember[]> {
  const resp = await apiFetch(teamPath(project, lead), { headers: authHeaders(), signal, cache: 'no-store' });
  if (resp.status === 404) return [];
  return readJson(resp);
}

export async function getTeamTranscript(project: string, lead: string, member: string, signal: AbortSignal): Promise<TeamTranscript> {
  const resp = await apiFetch(`${teamPath(project, lead)}/${encodeURIComponent(member)}`, { headers: authHeaders(), signal, cache: 'no-store' });
  return readJson(resp);
}


export interface SessionMetaWithProject extends SessionMeta {
  project_hash: string;
}

export interface ToolCallInfo {
  id: string;
  name: string;
  arguments: string;
  display: string;
}

/** `+N -M` of a successful `edit_file` result, counted by the daemon from the
 *  diff the result carries. `partial` when that diff was cut for length. */
export interface DiffStats {
  additions: number;
  deletions: number;
  partial?: boolean;
}

export interface ToolResultInfo {
  call_id: string;
  success: boolean;
  summary: string;
  line_count: number;
  images?: ImageData[];
  diff_stats?: DiffStats;
}

export interface SessionMessage {
  /** Original user turn from the verified event-log projection. */
  turn_id?: number;
  source_seq?: number;
  task_spec_pinned?: boolean;
  role: 'system' | 'user' | 'assistant' | 'tool';
  content: string;
  synthetic?: boolean;
  internal_origin?: string;
  internalOrigin?: string;
  tool_calls?: ToolCallInfo[];
  tool_result?: ToolResultInfo;
  artifacts?: unknown;
  images?: ImageData[];
  /** Epoch ms: a user's real turn start, or an assistant/tool's real completion.
   *  In-progress replies and older sessions may omit it; never replace it with
   *  the browser's current wall clock. */
  created_at?: number;
}

export interface TodoSourcePage {
  session_id: string; seq: number; offset: number; next_offset: number | null; total_chars: number; text: string;
}
export interface TodoSourceView {
  batch_seq: number | null; batch_index: number;
  sources: { seq: number; turn: number; at: number; chars: number; preview: string }[];
  todos: { content: string; status: 'pending' | 'in_progress' | 'completed' }[];
  page?: TodoSourcePage;
}
export async function getTodoSources(project: string, session: string, signal: AbortSignal,
  read?: { source_seq: number; batch_seq: number; batch_index: number; offset: number }): Promise<TodoSourceView> {
  const query = read ? '?' + new URLSearchParams(Object.entries(read).map(([key,value]) => [key,String(value)])) : '';
  const response = await apiFetch(`/projects/${encodeURIComponent(project)}/sessions/${encodeURIComponent(session)}/todo-sources${query}`, { signal, headers: authHeaders() });
  return readJson<TodoSourceView>(response);
}

export interface DisplayHistoryCursor { session: string; before: number; digest: string }

export interface TodoSnapshot {
  todo_state?: import('./lib/todoState').TodoItem[];
}

export interface SessionDetail extends TodoSnapshot {
  history_seed?: SessionMessage[];
  history_older?: DisplayHistoryCursor;
  summary_count?: number;
  /** Handed back as `known`, it asks only whether the session changed. */
  mark?: string;
  id: string;
  name: string;
  working_dir: string;
  created_at: number;
  updated_at: number;
  message_count: number;
  messages: SessionMessage[];
}

// NOTE: `/sessions` caps at the 50 most-recent sessions ACROSS ALL projects.
// For a project's full history use listProjectSessions; for finding a session
// anywhere use searchSessions. This capped list is only for cross-project
// lookups where 50 is enough (e.g. URL-restore of a recent session).
/** Bounded native-only metadata, ranked by project. Timestamps use epoch seconds. */
export async function sessionReferenceCandidates(q: string, cwd: string, signal?: AbortSignal): Promise<SessionMetaWithProject[]> {
  const resp = await apiFetch(`/sessions/references?q=${encodeURIComponent(q)}&cwd=${encodeURIComponent(cwd)}`, {
    headers: authHeaders(), signal,
  });
  return readJson(resp);
}

export async function listSessions(signal?: AbortSignal): Promise<SessionMetaWithProject[]> {
  const resp = await startupRead('/sessions', { signal, headers: authHeaders() });
  return readJson(resp);
}

// A single project's sessions, UNCAPPED (reads one bucket directly). This is
// what the sidebar shows — the global `/sessions` cap would otherwise starve a
// project of its own history when many other projects have newer sessions.
// The endpoint returns bare SessionMeta; every row is in `projectHash`, so we
// stamp it back on for the client's project-scoped dedup/filter.
export async function listProjectSessions(projectHash: string, signal?: AbortSignal): Promise<SessionMetaWithProject[]> {
  const resp = await startupRead(`/projects/${encodeURIComponent(projectHash)}/sessions`, {
    signal,
    headers: authHeaders(),
  });
  const list: SessionMeta[] = await readJson(resp);
  return list.map((m) => ({ ...m, project_hash: projectHash }));
}

// Cross-project session search by name, UNCAPPED. Backs the search modal so it
// can find a session in ANY project (the sidebar list itself is per-project).
export async function searchSessions(q: string, includeUnavailable = false): Promise<SessionMetaWithProject[]> {
  const resp = await apiFetch(`/sessions/search?q=${encodeURIComponent(q)}${includeUnavailable ? "&include_unavailable=true" : ""}`, {
    headers: authHeaders(),
  });
  return readJson(resp);
}

// Resolve a (short) session id to its full record across all projects, UNCAPPED.
// URL-restore only has a short id from the address bar; the capped `/sessions`
// can't locate an older session. Returns null when nothing matches.
export async function resolveSession(id: string): Promise<SessionMetaWithProject | null> {
  const resp = await startupRead(`/sessions/resolve/${encodeURIComponent(id)}`, {
    headers: authHeaders(),
  });
  if (resp.status === 404) return null;
  return readJson(resp);
}

/** What a runtime holding one session is doing — `null` when nobody holds it. */
export async function getSessionActivity(projectHash: string, sessionId: string): Promise<SessionHolder> {
  const resp = await apiFetch(`/projects/${encodeURIComponent(projectHash)}/sessions/${encodeURIComponent(sessionId)}/activity`, {
    headers: authHeaders(),
  });
  const body = await readJson(resp) as { activity?: unknown; opens_in_place?: unknown; in_terminal?: unknown };
  const activity = body?.activity;
  return {
    activity: activity === 'open' || activity === 'running' || activity === 'waiting' ? activity : null,
    opensInPlace: body?.opens_in_place === true,
    inTerminal: body?.in_terminal === true,
  };
}

function sessionPath(projectHash: string, sessionId: string): string {
  return `/projects/${encodeURIComponent(projectHash)}/sessions/${encodeURIComponent(sessionId)}`;
}

export async function setSessionUnread(projectHash: string, sessionId: string, unread: boolean): Promise<void> {
  const resp = await apiFetch(`${sessionPath(projectHash, sessionId)}/unread`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ unread }),
  });
  if (!resp.ok) throw await failure(resp);
}

/** A session whose last turn was cut off when its process went away. */
export interface InterruptedSession {
  project_hash: string;
  id: string;
  name: string;
  working_dir: string;
  /** When it last did something, Unix milliseconds. */
  at: number;
  /** Nothing was done with the message yet: opening the session sends it. */
  unanswered: boolean;
}

export async function listInterruptedSessions(): Promise<InterruptedSession[]> {
  const resp = await apiFetch('/sessions/interrupted', { headers: authHeaders() });
  const list: unknown = await readJson(resp);
  return Array.isArray(list) ? list as InterruptedSession[] : [];
}

export async function closeInterruptedSession(projectHash: string, sessionId: string): Promise<void> {
  const resp = await apiFetch(`${sessionPath(projectHash, sessionId)}/interrupted/close`, {
    method: 'POST',
    headers: authHeaders(),
  });
  if (!resp.ok) throw await failure(resp);
}

export interface CreateSessionResponse {
  id: string;
  name: string;
  working_dir: string;
  project_hash: string;
  created_at: number;
}

export async function createSession(
  workingDir?: string,
  title?: string,
  sync?: boolean,
): Promise<CreateSessionResponse> {
  const body: Record<string, string | boolean> = {};
  if (workingDir) body.working_dir = workingDir;
  if (title) body.title = title;
  // 仅在 webui 开启同步时让后端广播会话切换，使 sync 模式 TUI 跟随新建（issue #850）。
  if (sync) body.sync = true;
  const resp = await apiFetch('/sessions', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(body),
  });
  return readJson(resp);
}

export async function renameSession(
  projectHash: string,
  sessionId: string,
  name: string,
): Promise<void> {
  const resp = await apiFetch(
    `/projects/${encodeURIComponent(projectHash)}/sessions/${encodeURIComponent(sessionId)}/rename`,
    {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json', ...authHeaders() },
      body: JSON.stringify({ name }),
    },
  );
  if (!resp.ok) throw await failure(resp);
}

export class DeleteSessionError extends SaidError {
  readonly code?: string;

  constructor(message: string, code?: string) {
    super(message);
    this.name = 'DeleteSessionError';
    this.code = code;
  }
}

export async function deleteSession(
  projectHash: string,
  sessionId: string,
): Promise<void> {
  const resp = await apiFetch(
    `/projects/${encodeURIComponent(projectHash)}/sessions/${encodeURIComponent(sessionId)}`,
    { method: 'DELETE', headers: authHeaders() },
  );
  if (!resp.ok) {
    const error = await failure(resp);
    throw new DeleteSessionError(error.message, error.code);
  }
}

// --- Config types ---

export interface ProviderInfo {
  name: string;
  type: string;
  model: string;
  supports_vision: boolean;
  supports_vision_override: boolean | null;
  base_url?: string;
  has_api_key: boolean;
  requires_login?: boolean;
  is_default: boolean;
  context_window?: number;
  /** Whether prior-turn reasoning (思维链) is echoed back to the model:
   * `"preserve"` (echo only turns that had it) / `"exclude"`, or absent/null =
   * auto-detect from the model. (`"include"` — always echo, placeholder when
   * missing — is also accepted but reserved for auto-detected models.) */
  reasoning_history?: string | null;
  max_tokens?: number | null;
  /** The account this model hangs off (missing from an older daemon). */
  account?: string | null;
  /** The model's own display name. */
  display_name?: string | null;
  /** The default reasoning level; absent/null is the endpoint's own default. */
  reasoning_effort?: string | null;
  /** The levels this model declares; absent/null is no declaration. */
  reasoning_effort_levels?: string[] | null;
  /** CodingPlan-managed: shown, never edited (server-decided). */
  managed?: boolean;
}

export interface ProviderAccountInfo {
  id: string;
  provider: string;
  display_name?: string;
  type: string;
  base_url?: string;
  has_api_key: boolean;
  header_names?: string[];
  model_ids: string[];
  legacy: boolean;
  managed: boolean;
  /** What to call it: its own name, else its id, else the vendor's. */
  label?: string;
  /** The vendor or protocol it speaks, by name. */
  preset_name?: string;
  /** A generic protocol pointed at the person's own endpoint. */
  custom?: boolean;
  /** Its models can be listed from the endpoint. */
  discoverable?: boolean;
  /** Its endpoint can be checked after a save. */
  probeable?: boolean;
}

export interface ProviderPresetInfo {
  id: string;
  display_name: string;
  type: string;
  default_base_url?: string;
  requires_api_key: boolean;
  /** Missing when a newer WebUI is temporarily paired with an older daemon. */
  model_source?: 'embedded' | 'discovery_api' | 'manual';
  /** Its models can be listed from the endpoint. */
  discoverable?: boolean;
  connections?: { type: string; base_urls: string[] }[];
}

export interface DiscoveredModelInfo {
  id: string;
  catalog_only?: boolean;
  catalog_default_effort?: string;
  supports_vision?: boolean;
  reasoning_effort_levels?: string[];
  reasoning_effort?: string;
  name?: string;
  context_window?: number;
  max_tokens?: number;
}

export interface NotificationConfigInfo {
  enabled: boolean;
  min_duration_secs: number;
  bell: boolean;
}

export interface ConfigInfo {
  vision_preprocessor_provider?: string | null;
  vision_preprocessor_status?: 'unconfigured' | 'resolved' | 'unresolvable' | 'unsupported';
  path: string;
  default_provider: string;
  default_workdir?: string;
  providers: ProviderInfo[];
  /** Reusable connection identities. API keys are intentionally never returned. */
  provider_accounts?: ProviderAccountInfo[];
  /** Compiled provider catalog shared with the TUI add-provider flow. */
  provider_presets?: ProviderPresetInfo[];
  /** Generic protocols for a custom endpoint (OpenAI-compatible, …). */
  provider_protocols?: ProviderPresetInfo[];
  /** Every reasoning level this build knows, in canonical order. */
  reasoning_effort_levels?: string[];
  /** 完成通知配置；旧 daemon 未暴露时为 undefined，前端回退默认值。 */
  notifications?: NotificationConfigInfo;
  /** One line for each setting in the file that did not take effect. Only on
   * the answers that read it: `GET /config` and `POST /config/reload`. */
  config_warnings?: string[];
}

export async function getConfig(): Promise<ConfigInfo> {
  const resp = await apiFetch('/config', { headers: authHeaders() });
  const config = await readJson<ConfigInfo>(resp);
  configRead(config.config_warnings);
  return config;
}

export async function saveVisionPreprocessor(provider: string): Promise<ConfigInfo> {
  return readJson(await apiFetch('/config/vision-preprocessor', {
    method: 'POST', headers: { ...authHeaders(), 'Content-Type': 'application/json' }, body: JSON.stringify({ provider }),
  }));
}

/** Trigger a hot-reload of config from disk (POST /config/reload). */
export interface ConfigReloadResult extends ConfigInfo {
  live_provider_sync?: {
    status: 'unbound' | 'unchanged' | 'reloaded' | 'pending' | 'invalid' | 'failed';
    provider: string | null;
    message: string | null;
  };
}

export async function postConfigReload(): Promise<ConfigReloadResult> {
  const resp = await apiFetch('/config/reload', {
    method: 'POST',
    headers: authHeaders(),
  });
  const config = await readJson<ConfigReloadResult>(resp);
  configRead(config.config_warnings);
  return config;
}

// --- Projects types ---

export interface ProjectInfo {
  pinned?: boolean;
  hidden?: boolean;
  hash: string;
  name: string;
  working_dir: string;
  description?: string;
  session_count: number;
  created_at: number;
  last_updated: number;
}

export async function getProjects(signal?: AbortSignal): Promise<ProjectInfo[]> {
  const resp = await startupRead('/projects', { signal, headers: authHeaders() });
  const body: unknown = await readJson(resp);
  if (!Array.isArray(body)) throw new SaidError(pageText('net.invalid'));
  return body as ProjectInfo[];
}

// --- Current project state ---

export interface ProjectState {
  working_dir: string;
  previous_dir?: string;
  recent_dirs?: string[];
  name?: string;
  // Physical session-bucket hash for `working_dir`. The sidebar scopes its
  // list by this (not the mutable `working_dir` string) so sessions whose
  // stored working_dir was restamped can't leak across projects.
  project_hash?: string;
  /** Whether this host can run runtime packages; only the Android app can. */
  runtime_packages?: boolean;
}

export async function getProject(): Promise<ProjectState> {
  const resp = await apiFetch('/project', { headers: authHeaders() });
  return readJson(resp);
}


export interface GitBranchState {
  working_dir: string;
  branch: string | null;
  vcs?: 'jj';
  label?: string;
}

export async function getGitBranch(dir: string, signal?: AbortSignal): Promise<GitBranchState> {
  const response = await apiFetch(`/project/git-branch?dir=${encodeURIComponent(dir)}`, {
    headers: authHeaders(), signal,
  });
  return readJson(response);
}


// --- MCP server status ---

export interface McpServerInfo {
  name: string;
  status: string;
  tool_count?: number;
  error?: string;
}

export interface McpStatusInfo {
  /** Echo this exact project on trust. Older daemons cannot verify a target. */
  working_dir?: string;
  writable?: boolean;
  source?: 'live' | 'daemon';
  transports?: Record<string, 'stdio' | 'http'>;
  user_servers?: string[];
  servers: McpServerInfo[];
  /** Whether the current project is trusted for MCP. Absent on older daemons — treat as untrusted. */
  trusted?: boolean;
  /** Names of MCP servers withheld because the project is untrusted. Absent on older daemons — treat as empty. */
  blocked?: string[];
}

/** Current-session pause overlay; does not change per-server configuration. */
export async function getMcpSession(session: string): Promise<{ paused: boolean }> {
  return readJson(await apiFetch(`/live/mcp/session?session=${encodeURIComponent(session)}`, { headers: authHeaders() }));
}
export async function setMcpSession(session: string, paused: boolean): Promise<{ paused: boolean }> {
  return readJson(await apiFetch('/live/mcp/session', {
    method: 'POST', headers: { ...authHeaders(), 'Content-Type': 'application/json' },
    body: JSON.stringify({ session, paused }),
  }));
}

export async function getMcpStatus(): Promise<McpStatusInfo> {
  const resp = await apiFetch('/mcp/status', { headers: authHeaders() });
  return readJson(resp);
}

/** Trust the project shown in the MCP list. The write can succeed even if reload fails. */
export async function postLiveMcpTrust(workingDir: string): Promise<{ ok: boolean; trusted?: boolean; error?: string }> {
  const resp = await apiFetch('/live/mcp/trust', {
    method: 'POST',
    headers: { ...authHeaders(), 'Content-Type': 'application/json' },
    body: JSON.stringify({ working_dir: workingDir }),
  });
  return readJson(resp);
}

// --- User-invocable skills (for the input "+" attach menu) ---

export interface SkillInfo {
  removable?: boolean;
  name: string;
  display_name?: string;
  description: string;
}

export async function getSkills(): Promise<SkillInfo[]> {
  const resp = await apiFetch('/skills', { headers: authHeaders() });
  const value: unknown = await readJson(resp);
  if (!Array.isArray(value) || value.some(item => !item || typeof item.name !== 'string' || typeof item.description !== 'string' || (item.display_name !== undefined && typeof item.display_name !== 'string'))) {
    throw new SaidError(pageText('net.invalid'));
  }
  return value as SkillInfo[];
}

// --- Remote access (relay or local network) status ---

export interface PgyInfo {
  installed: boolean;
  ipv4: string | null;
}

export interface TunnelStatus {
  relay_start_supported?: boolean;
  mode?: 'relay' | 'lan';
  relay_error?: string | null;
  bind_host: string;
  port: number;
  /** Remote access is available through a relay or a non-loopback listener. */
  reachable: boolean;
  pgy: PgyInfo;
  /** Authenticated phone URL; relay preferred, LAN as an explicit alternative. */
  remote_url: string | null;
  /** SVG string of the QR code for remote_url; null when not usable */
  qr_svg: string | null;
}

export type RemoteDevice = { id: string; name: string; created: number; expires: number };

export async function listRemoteDevices(): Promise<RemoteDevice[]> {
  const resp = await apiFetch('/tunnel/devices', { headers: authHeaders() });
  if (resp.status === 404 || resp.status === 403) return [];
  const devices = await readJson<RemoteDevice[]>(resp);
  return Array.isArray(devices) ? devices : [];
}

export async function revokeRemoteDevice(id: string): Promise<void> {
  const resp = await apiFetch('/tunnel/devices/' + encodeURIComponent(id), {
    method: 'DELETE', headers: authHeaders(),
  });
  if (!resp.ok && resp.status !== 404) throw await failure(resp);
}

export async function getTunnelStatus(): Promise<TunnelStatus> {
  const resp = await apiFetch('/tunnel/status', { headers: authHeaders() });
  return readJson(resp);
}

/** Explicitly enable remote access through the current terminal host. */
export async function startTunnelRelay(signal?: AbortSignal): Promise<TunnelStatus> {
  const resp = await apiFetch('/tunnel/start', {
    method: 'POST', headers: { ...authHeaders(), 'Content-Type': 'application/json' },
    body: '{}', signal,
  });
  if (!resp.ok) throw await failure(resp);
  return getTunnelStatus();
}

// --- Provider CRUD ---

export async function discoverProviderModels(body: {
  headers?: Record<string, string | null>;
  type: string;
  base_url: string;
  api_key?: string;
  provider_name?: string;
}): Promise<DiscoveredModelInfo[]> {
  const r = await apiFetch('/providers/discover-models', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(body),
  });
  const payload = await readJson<{ models?: unknown }>(r);
  if (!Array.isArray(payload.models)) throw new SaidError(pageText('net.invalid'));
  return payload.models as DiscoveredModelInfo[];
}

// --- Provider accounts (account → models), written by the shared provider book ---

/** No live session answers here: the page has to be connected to one first. */
export function sessionNotConnected(error: unknown): boolean {
  return error instanceof ApiCallError && (error.code === 'unbound' || error.code === 'runtime_unavailable');
}

/** A refusal from the daemon: `code` names it so the page can say it in the
 * person's language; `message` is the daemon's own words. */
export class ApiCallError extends SaidError {
  code?: string;
  status: number;
  constructor(message: string, status: number, code?: string) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

export class RelayRejectedError extends ApiCallError {
  constructor(code: 'daemon_offline' | 'daemon_busy') {
    super(pageText(code === 'daemon_busy' ? 'net.relayBusy' : 'net.relayOffline'), 503, code);
  }
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const r = await apiFetch(path, {
    method,
    headers: body === undefined ? authHeaders() : { 'Content-Type': 'application/json', ...authHeaders() },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return readJson<T>(r);
}

const enc = encodeURIComponent;

export interface NewModelBody {
  model: string;
  display_name?: string;
  context_window?: number;
  max_tokens?: number;
  supports_vision?: boolean;
  reasoning_effort?: string;
  reasoning_effort_levels?: string[];
}

export interface CreateAccountBody {
  headers?: Record<string, string | null>;
  /** Required for a custom protocol; a vendor preset defaults to its own id. */
  id?: string;
  /** A vendor preset id or a protocol id. */
  provider: string;
  protocol?: string;
  display_name?: string;
  base_url?: string;
  api_key?: string;
  models: NewModelBody[];
  set_default?: boolean;
}

/** POST /provider-accounts — an account and its models in one write. */
export function createAccount(body: CreateAccountBody) {
  return call<{ account: string; models: string[]; config: ConfigInfo }>('POST', '/provider-accounts', body);
}

export interface EditAccountBody {
  headers?: Record<string, string | null>;
  /** Empty clears the name. */
  display_name?: string;
  /** Empty falls back to the protocol's own endpoint. */
  base_url?: string;
  /** Empty or omitted keeps the stored key. */
  api_key?: string;
}

/** PATCH /provider-accounts/:id — the connection every model on it shares. */
export function editAccount(account: Pick<ProviderAccountInfo, 'id' | 'provider' | 'base_url' | 'has_api_key'>, body: EditAccountBody) {
  const { id, provider, base_url, has_api_key } = account;
  return call<{ config: ConfigInfo }>('PATCH', `/provider-accounts/${enc(id)}`, {
    ...body, expected_connection: { provider, base_url, has_api_key },
  });
}

/** DELETE /provider-accounts/:id — the account and every model on it. */
export function deleteAccount(id: string) {
  return call<{ config: ConfigInfo }>('DELETE', `/provider-accounts/${enc(id)}`);
}

/** POST /provider-accounts/:id/models */
export function addAccountModels(id: string, models: NewModelBody[]) {
  return call<{ created: string[]; config: ConfigInfo }>('POST', `/provider-accounts/${enc(id)}/models`, { models });
}

export interface EditModelBody {
  model?: string;
  /** Empty clears the name. */
  display_name?: string;
  context_window?: number;
  max_tokens?: number;
  clear_max_tokens?: boolean;
  supports_vision?: boolean;
  clear_supports_vision?: boolean;
  reasoning_effort?: string;
  clear_reasoning_effort?: boolean;
  reasoning_effort_levels?: string[];
  clear_reasoning_effort_levels?: boolean;
  /** `preserve` / `exclude` / `include`. */
  reasoning_history?: string;
  clear_reasoning_history?: boolean;
}

/** PATCH /model-profiles/:id — one model's own settings; its account is untouched. */
export function editModelProfile(id: string, body: EditModelBody) {
  return call<{ config: ConfigInfo }>('PATCH', `/model-profiles/${enc(id)}`, body);
}

/** DELETE /model-profiles/:id */
export function deleteModelProfile(id: string) {
  return call<{ config: ConfigInfo }>('DELETE', `/model-profiles/${enc(id)}`);
}

/** POST /model-profiles/:id/default */
export function setDefaultModel(id: string) {
  return call<{ config: ConfigInfo }>('POST', `/model-profiles/${enc(id)}/default`);
}

export type ProbeResult =
  | { probed: false; reason: 'managed' | 'no_endpoint' | 'unsupported_protocol' }
  | {
      probed: true;
      ok: boolean;
      kind: 'reachable' | 'key_rejected' | 'model_missing' | 'wrong_path' | 'unreachable' | 'unexpected';
      message: string;
      /** A base URL that answered, when the saved one is a `/v1` away. */
      fix?: string | null;
    };

/** POST /provider-accounts/:id/probe — one request to the endpoint as saved. */
export function probeAccount(id: string, selection?: string) {
  return call<ProbeResult>('POST', `/provider-accounts/${enc(id)}/probe`, selection ? { selection } : {});
}


// --- Filesystem browsing ---

export interface FsListResult {
  path: string;
  dirs: string[];
  /** Regular files in the directory (webui file picker). */
  files?: string[];
  /** Daemon host OS (`std::env::consts::OS`); path normalization keys off it. */
  os?: string;
}

export async function listDir(path: string): Promise<FsListResult> {
  const resp = await apiFetch('/fs/list?path=' + encodeURIComponent(path), {
    headers: authHeaders(),
  });
  return readJson(resp);
}

/** One `@`-mention search hit: `path` is relative to the searched dir,
 * forward-slashed; directories end with `/`. */
export interface FsSearchMatch {
  path: string;
  is_dir: boolean;
}

export interface FsSearchResult {
  path: string;
  matches: FsSearchMatch[];
  /** There are matches beyond these (searches by name). */
  more?: boolean;
  /** Why the search was refused, when it was. */
  error?: string;
}

/** Recursive, gitignore-aware `@`-mention search under `dir`. `token` is the raw
 * text typed after `@` (may embed a scope like `src/apply`); the daemon splits
 * and matches it with the SAME cross-level substring logic as the CLI popup.
 * Pass an `AbortSignal` so a superseded keystroke's request can be cancelled. */
export async function searchFiles(
  dir: string,
  token: string,
  signal?: AbortSignal,
  /** Match file and folder names only, not the folders on the way. */
  names = false,
): Promise<FsSearchResult> {
  const resp = await apiFetch(
    '/fs/search?path=' + encodeURIComponent(dir) + '&q=' + encodeURIComponent(token) + (names ? '&names=true' : ''),
    { headers: authHeaders(), signal },
  );
  return readJson(resp);
}

// --- Create directory ---

export async function mkdir(path: string): Promise<{ path: string }> {
  const r = await apiFetch('/fs/mkdir', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ path }),
  });
  return readJson(r);
}

/** Open an existing file inside the active session's bound working directory. */
export async function openWorkspaceFile(path: string, sessionId?: string): Promise<void> {
  const r = await apiFetch('/fs/open', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ path, session_id: sessionId }),
  });
  if (!r.ok) throw await failure(r);
}

// --- Change working directory ---

export interface CdResponse {
  session_id?: string;
  success: boolean;
  message: string;
  current_dir: string;
  project_hash: string;
}

/** Switch the daemon's current working directory.
 *  Always updates the live project state (so a webui switch survives refresh);
 *  `setDefault` also persists it as the configured default (across restarts). */
export async function changeDir(path: string, setDefault = false): Promise<CdResponse> {
  const resp = await apiFetch('/cd', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      ...authHeaders(),
    },
    body: JSON.stringify({ path, set_default: setDefault }),
  });
  return readJson(resp);
}

/** Hide a workspace group, preserving its directory and all sessions. */
export async function deleteProject(hash: string): Promise<void> {
  const resp = await apiFetch(`/projects/${encodeURIComponent(hash)}`, {
    method: 'DELETE',
    headers: authHeaders(),
  });
  if (!resp.ok) throw await failure(resp);
  notifyProjectsChanged(hash, { hidden: true });
}

export function notifyProjectsChanged(hash: string, patch: { pinned?: boolean; hidden?: boolean }): void {
  if (typeof window !== 'undefined') window.dispatchEvent(new CustomEvent('atomcode:projects-changed', { detail: { hash, patch } }));
}

export async function updateProject(hash: string, patch: { pinned?: boolean; hidden?: boolean }): Promise<void> {
  const resp = await apiFetch(`/projects/${encodeURIComponent(hash)}`, {
    method: 'PATCH', headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(patch),
  });
  if (!resp.ok) throw await failure(resp);
  notifyProjectsChanged(hash, patch);
}

// --- Session detail (messages endpoint exists) ---

export async function getSession(
  projectHash: string,
  sessionId: string,
  signal?: AbortSignal,
  before?: DisplayHistoryCursor,
  recent = false,
): Promise<SessionDetail> {
  const query = before ? `?before=${encodeURIComponent(JSON.stringify(before))}` : recent ? '?recent=true' : '';
  const resp = await startupRead(`/projects/${projectHash}/sessions/${sessionId}${query}`, {
    headers: authHeaders(),
    signal,
  });
  return readJson(resp);
}

/** Bounded display read; export/search callers keep getSession's full contract. */
export function getSessionPage(projectHash: string, sessionId: string, signal?: AbortSignal, before?: DisplayHistoryCursor) {
  return getSession(projectHash, sessionId, signal, before, true);
}

/** The newest page again, or null while it is still the one marked `known`. */
export async function getSessionPageIfChanged(projectHash: string, sessionId: string, known: string | undefined, signal?: AbortSignal): Promise<SessionDetail | null> {
  if (!known) return getSessionPage(projectHash, sessionId, signal);
  const resp = await startupRead(`/projects/${projectHash}/sessions/${sessionId}?recent=true&known=${encodeURIComponent(known)}`, {
    headers: authHeaders(),
    signal,
  });
  const answer: SessionDetail & { unchanged?: boolean } = await readJson(resp);
  return answer.unchanged ? null : answer;
}

export interface TranscriptStep {
  text: string;
  reasoning: string;
  tools: { id: string; name: string; args: string; result: string | null; is_error: boolean | null; dsh_presentation?: DshPresentation }[];
}
interface LogPosition { seq: number; at: number }
export interface DshPresentation {
  owner: string; digest: string; meta: unknown;
  window?: { round: number; start: LogPosition; asked: LogPosition; result: LogPosition; end: LogPosition & {stop: string} } | null;
}
export interface TranscriptTurn {
  file_changes?: import('./lib/turnArtifacts').TurnFiles;
  user_images?: ImageData[];
  user_truncated?: boolean;
  started_at?: number;
  ts?: number;
  steps?: TranscriptStep[];
  turn_id: number;
  user: string;
  assistant: string;
  reasoning?: string;
  tools?: { name: string; args: string; result: string; is_error: boolean }[];
  undone: boolean;
}

export async function getSessionTranscript(projectHash: string, sessionId: string, signal?: AbortSignal, detail?: { callId?: string; turnId?: number; turnIds?: number[]; all?: boolean; index?: boolean }): Promise<{ session_id: string; turns: TranscriptTurn[] }> {
  const query = new URLSearchParams();
  if (detail?.callId) query.set('tool_call_id', detail.callId);
  if (detail?.turnId != null) query.set('turn_id', String(detail.turnId));
  if (detail?.turnIds) query.set('turn_ids', detail.turnIds.join(','));
  if (detail?.all) query.set('detail', 'true');
  if (detail?.index) query.set('summary', 'true');
  const params = query.toString();
  const suffix = params ? `?${params}` : '';
  const resp = await apiFetch(`/projects/${encodeURIComponent(projectHash)}/sessions/${encodeURIComponent(sessionId)}/transcript${suffix}`, { headers: authHeaders(), signal });
  return readJson(resp);
}

// --- Live session (multi-tab real-time sync) ---

/** Approval mode: 'build' = interactive approval, 'plan' = read-only exploration,
 *  'bypass' = Auto (auto-approve everything). Mirrors the daemon `ApprovalMode`
 *  while preserving the established wire value. */
export type ApprovalMode = 'build' | 'plan' | 'bypass' | 'accept_edits';

export interface ApprovalModeResponse {
  ok: boolean;
  mode: ApprovalMode;
}

export interface TurnStats {
  turn_id?: number;
  duration_ms: number;
  rounds: number;
  tool_calls: number;
  prompt_tokens: number;
  completion_tokens: number;
  cached_tokens: number;
}

export type PolicyRecoveryAction =
  | 'complete_externally'
  | 'skip_step'
  | 'view_safe_instructions'
  | 'end_task';

export interface PolicyInterventionEvent {
  type: 'policy_intervention';
  intervention_id: number;
  code: string;
  actions: PolicyRecoveryAction[];
}

export interface GoalRecoveryProgress {
  waiting_for_quota?: boolean;
  kind: 'provider' | 'evaluator';
  attempt: number;
  max_attempts: number;
  retry_in_secs: number;
}
export interface LiveGoalProgress {
  control_id?: string;
  active: boolean;
  phase: string;
  terminal?: 'met' | 'stopped' | 'failed' | 'cancelled' | null;
  round?: number;
  condition?: string;
  elapsed_secs?: number;
  last_reason: string | null;
  recovery?: GoalRecoveryProgress | null;
}

export interface LiveLoopProgress {
  active: boolean;
  label: string;
  round: number;
  elapsed_secs: number;
  last_reason: string | null;
  recovery?: GoalRecoveryProgress | null;
}

export type LiveWireEvent =
  | { type: 'context_compacting'; active: boolean; elapsed_ms?: number; utilization?: number } & CompactEnding
  | { type: 'context_summary'; count: number; record: boolean }
  | (TodoSnapshot & { type: 'snapshot'; history_seed?: SessionMessage[]; history_older?: DisplayHistoryCursor; summary_count?: number; messages: SessionMessage[]; session_id: string; project_hash: string; provider: string; model?: string | null; mode: ApprovalMode; goal?: LiveGoalProgress | null; loop_progress?: LiveLoopProgress | null; terminal?: 'here' | 'beside' })
  | ({ type: 'goal_changed' } & LiveGoalProgress)
  | ({ type: 'loop_changed' } & LiveLoopProgress)
  | { type: 'provider'; provider: string; model?: string | null }
  | { type: 'provider_selection_pending'; current: {provider:string;model:string}|null }
  | { type: 'model'; model: string | null }
  | { type: 'reasoning_effort'; provider: string; effort: string | null; applicable: boolean; transition?: { previous: string | null; next_turn: boolean } }
  | { type: 'mode'; mode: ApprovalMode }
  | { type: 'user'; text: string; images?: ImageData[]; client_input_id?: string; turn_id?: number }
  | { type: 'text'; content: string }
  | { type: 'reasoning'; content: string }
  | { type: 'tool_start'; id: string; name: string; arguments: string }
  | { type: 'tool_output'; chunk: string }
  | { type: 'tool_progress'; id: string; progress: string }
  | { type: 'tool_result'; id: string; name: string; output: string; success: boolean; duration_ms: number; images?: ImageData[]; diff_stats?: DiffStats }
  | { type: 'tokens'; prompt: number; completion: number; total: number }
  | { type: 'state'; running: boolean; stop_reason?: string; message?: string; stats?: TurnStats }
  | { type: 'error'; message: string }
  | { type: 'warning'; message: string }
  | { type: 'provider_retry'; message: string }
  | { type: 'persistence_warning'; message: string }
  | { type: 'rate_limited'; reset_at_display: string; reset_label: string; secs_until_reset: number | null; auto_resuming: boolean; server_message?: string | null }
  | { type: 'permission_resolved'; request_id: number }
  | { type: 'permission_request'; request_id?: number; session_scoped?: boolean; approval_id: string; tool_name: string; reason: string; call_id: string; arguments: string; allow_all_bash?: boolean; once?: boolean; can_edit_command?: boolean; project_rule?: { rule: string; file: string } }
  | { type: 'user_input_request'; request_id: number; header: string; question: string; mode: 'single' | 'multiple' | 'text'; options: { label: string; description?: string }[] }
  | { type: 'user_input_resolved'; request_id: number }
  | PolicyInterventionEvent
  | { type: 'policy_intervention_resolved'; intervention_id: number; action: PolicyRecoveryAction }
  | { type: 'policy_intervention_cleared'; intervention_id: number }
  | { type: 'steered'; count: number; inputs: { text: string; images: ImageData[] }[]; client_input_ids: Array<string | null> }
  | { type: 'queue_changed'; items: LiveQueuedItem[]; removed?: string[] }
  /** Handed back to its sender: one that was queued, or one already shown that
   *  was stopped while a hook was still judging it. */
  | { type: 'queue_withdrawn'; client_input_id: string; text: string; images: ImageData[] }
  /** `handed_over`: the session left behind keeps its runtime, and its queue. */
  | { type: 'session_switched'; session_id: string; handed_over?: boolean }
  /** Part of the conversation was taken back elsewhere; a new connection has it as it stands. */
  | { type: 'history_changed' }
  | { type: 'session_renamed'; session_id: string; name: string }
  | { type: 'working_dir'; working_dir: string }
  | { type: 'command_output'; text: string };

export async function streamLive(
  onEvent: (e: LiveWireEvent) => void,
  signal?: AbortSignal,
  sessionId?: string | null,
  // Called on every chunk received (events AND the 15s keepalive ping) so the
  // caller can run a staleness watchdog that reconnects a silently-dead stream.
  onActivity?: () => void,
): Promise<void> {
  const params = sessionId ? `?recent=true&session_id=${encodeURIComponent(sessionId)}` : '?recent=true';
  const resp = await apiFetch(`/live${params}`, { headers: authHeaders(), signal });
  await readEventStream(resp, onEvent, { onActivity, signal });
}

/** One message waiting to run after the current live turn (issue #1909). */
export interface LiveQueuedItem {
  /** A recovered draft requires explicit confirmation. */
  recovered?: boolean;
  client_input_id: string;
  text: string;
  /** How many pictures ride with it; the bytes stay on the server. */
  images: number;
}

/**
 * 引导 (`steer`: hand it to the running turn now, without stopping it) or
 * remove one queued message. `false` when it was not queued any more.
 */
export async function postLiveQueueAction(
  clientInputId: string,
  action: 'steer' | 'remove',
  sessionId?: string | null,
): Promise<boolean> {
  const resp = await apiFetch('/live/queue/action', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({
      client_input_id: clientInputId,
      action,
      ...(sessionId ? { session_id: sessionId } : {}),
    }),
  });
  const body = await readJson(resp) as { applied?: boolean; error?: string };
  if (body.error) throw new Error(body.error);
  return body.applied === true;
}

export interface LiveSubmitReceipt<D> {
  disposition: D;
  binding_id?: string;
  generation: number;
  turn_id: number;
  provider?: string;
  providerChangeApplied?: boolean;
}

/** Send a message to the live runtime: a new turn, or a steer into the running one. */
export async function postLiveMessage(
  message: string,
  images?: ImageData[],
  provider?: string,
  sessionId?: string | null,
  clientInputId?: string,
): Promise<LiveSubmitReceipt<'started' | 'steered'>> {
  const receipt = await submitLive(message, images, provider, sessionId, clientInputId, false);
  if (receipt.disposition === 'queued') throw new SaidError(pageText('net.invalid'));
  return receipt as LiveSubmitReceipt<'started' | 'steered'>;
}

/**
 * Queue a message to run as its own turn after the running one ends by itself
 * (issue #1909). With no turn running it goes out now: `started`, or `steered`
 * when another front end's send opened a turn first. Either way it was
 * delivered, so neither is a failure to hand back.
 */
export async function postLiveQueue(
  message: string,
  images: ImageData[] | undefined,
  provider: string | undefined,
  sessionId: string | null | undefined,
  clientInputId: string,
): Promise<LiveSubmitReceipt<'started' | 'steered' | 'queued'>> {
  return submitLive(message, images, provider, sessionId, clientInputId, true);
}

async function submitLive(
  message: string,
  images: ImageData[] | undefined,
  provider: string | undefined,
  sessionId: string | null | undefined,
  clientInputId: string | undefined,
  queue: boolean,
): Promise<LiveSubmitReceipt<'started' | 'steered' | 'queued'>> {
  const resp = await apiFetch('/live/message', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: encodeChatBody({
      message,
      ...(images && images.length ? { images } : {}),
      ...(provider ? { provider } : {}),
      ...(sessionId ? { session_id: sessionId } : {}),
      ...(clientInputId ? { client_input_id: clientInputId } : {}),
      ...(queue ? { queue: true } : {}),
    }),
  });
  const body = await readJson(resp) as {
    accepted?: boolean;
    disposition?: 'started' | 'steered' | 'queued';
    binding_id?: string;
    generation?: number;
    turn_id?: number;
    provider?: string;
    provider_change_applied?: boolean;
    error?: string;
  };
  if (!body.accepted) throw new Error(body.error ?? 'live runtime rejected the message');
  // Compatibility with a daemon from before typed submit receipts. The old
  // response only said `accepted:true`; treating it as started avoids rolling
  // back an input the server has already accepted and duplicating it on retry.
  if (body.disposition === undefined) {
    return { disposition: 'started', generation: 0, turn_id: 0 };
  }
  if (
    (body.disposition !== 'started' && body.disposition !== 'steered' && body.disposition !== 'queued') ||
    typeof body.generation !== 'number' ||
    typeof body.turn_id !== 'number'
  ) {
    throw new SaidError(pageText('net.invalid'));
  }
  return {
    disposition: body.disposition,
    generation: body.generation,
    turn_id: body.turn_id,
    ...(typeof body.binding_id === 'string' && body.binding_id.length > 0 && { binding_id: body.binding_id }),
    ...(typeof body.provider === 'string' ? { provider: body.provider } : {}),
    ...(typeof body.provider_change_applied === 'boolean'
      ? { providerChangeApplied: body.provider_change_applied }
      : {}),
  };
}

export interface LiveTurnTarget {
  binding_id: string;
  generation: number;
  turn_id: number;
}

export async function getStoppableTurn(session: string, signal: AbortSignal): Promise<LiveTurnTarget | null> {
  const response = await apiFetch('/live/stop-turn?' + new URLSearchParams({ session_id: session }), {
    headers: authHeaders(), signal, cache: 'no-store',
  });
  if (!response.ok) throw await failure(response);
  const turn = await readJson(response) as LiveTurnTarget | null;
  return turn && typeof turn.binding_id === 'string' && turn.binding_id.length > 0 &&
    Number.isSafeInteger(turn.generation) && Number.isSafeInteger(turn.turn_id) && turn.turn_id > 0 ? turn : null;
}

export async function postLiveStop(sessionId?: string | null, turn?: LiveTurnTarget): Promise<void> {
  const resp = await apiFetch(turn ? '/live/stop-turn' : '/live/stop', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(turn ? { ...turn, session_id: sessionId } : sessionId ? { session_id: sessionId } : {}),
  });
  const body = await readJson(resp) as { accepted?: boolean };
  if (!body.accepted) throw new SaidError(pageText('net.notStopped'));
}

export async function postLiveGoalStart(sessionId: string, condition: string): Promise<void> {
  const resp = await apiFetch('/live/goal/start', {
    method: 'POST',
    headers: { ...authHeaders(), 'Content-Type': 'application/json' },
    body: JSON.stringify({ session_id: sessionId, condition }),
  });
  const body = await readJson<{ accepted?: boolean; error?: string }>(resp);
  if (body.accepted !== true) throw new Error(body.error ?? 'Goal start rejected');
}

export async function postLiveGoalAction(sessionId: string, controlId: string, action: 'pause' | 'remove'): Promise<void> {
  const resp = await apiFetch('/live/goal/action', {
    method: 'POST',
    headers: { ...authHeaders(), 'Content-Type': 'application/json' },
    body: JSON.stringify({ session_id: sessionId, control_id: controlId, action }),
  });
  const body = await readJson<{ accepted?: boolean; error?: string }>(resp);
  if (body.accepted !== true) throw new Error(body.error ?? 'Goal action rejected');
}

/** Sync-mode manual compaction: dispatch a compaction against the shared live
 *  runtime, its summary keeping to `focus` when one is given. `accepted:false`
 *  means no live runtime is bound (nothing to compact). */
export async function postLiveCompact(sessionId: string, focus = ''): Promise<{ accepted: boolean }> {
  const resp = await apiFetch('/live/compact', {
    method: 'POST',
    headers: authHeaders(),
    body: JSON.stringify({ session_id: sessionId, focus: focus.trim() || undefined }),
  });
  const body = await readJson(resp) as { accepted?: boolean };
  return { accepted: body.accepted === true };
}

/** Ask the bound native runtime to resume an existing session. */
export async function postLiveSwitchSession(
  sessionId: string,
  /** Take the embedded terminal along: `now` because the person asked for it,
   *  `when_free` only if that disturbs no other window or running task. */
  follow?: 'now' | 'when_free',
): Promise<{
  ok: boolean;
  activeTurn: boolean;
  error?: string;
  /** Where the runtime is now: a copy's own id when `forkedFrom` is set. */
  sessionId?: string;
  /** The session asked for, when another atomcode held it and a copy was opened. */
  forkedFrom?: string;
  /** The session whose runtime moved: only its stream announces the switch.
   *  Absent when the session opened on a runtime of its own. */
  movedFrom?: string;
}> {
  const resp = await apiFetch('/live/switch_session', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ session_id: sessionId, ...(follow ? { follow } : {}) }),
  });
  const body = await readJson(resp) as {
    ok?: boolean;
    active_turn?: boolean;
    code?: string | null;
    error?: string;
    session_id?: string | null;
    forked_from?: string | null;
    moved_from?: string | null;
  };
  // Nothing is running yet (a daemon just started): there is no runtime to
  // move, and subscribing to the session starts one. To the page that is a
  // session opened on a runtime of its own.
  if (body.ok !== true && (body.code === 'unbound' || /^session switch rejected: Unbound$/.test(body.error ?? ''))) return { ok: true, activeTurn: false };
  return {
    ok: body.ok === true,
    // Older embedded daemons flattened Busy into a nested debug string.
    activeTurn: body.active_turn === true || (body.ok !== true && /\bcoding runtime is busy\b/i.test(body.error ?? '')),
    error: body.error,
    ...(body.session_id ? { sessionId: body.session_id } : {}),
    ...(body.forked_from ? { forkedFrom: body.forked_from } : {}),
    ...(body.moved_from ? { movedFrom: body.moved_from } : {}),
  };
}

/** Sync-mode model switch: notify the daemon immediately when the dropdown
 *  changes (not just on send), so the TUI header and other tabs follow. */
export async function postLiveProvider(
  provider: string,
  sessionId?: string | null,
): Promise<{ ok: boolean; activeTurn: boolean; error?: string; warning?: string }> {
  const resp = await apiFetch('/live/provider', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ provider, persist: true, ...(sessionId ? { session_id: sessionId } : {}) }),
  });
  // A business rejection (e.g. active_turn) is NOT thrown — the caller reverts its
  // optimistic selection and shows a notice. Only transport failures throw.
  const body = await readJson(resp) as { ok?: boolean; active_turn?: boolean; error?: string; warning?: string };
  return { ok: body.ok === true, activeTurn: body.active_turn === true, error: body.error, warning: body.warning };
}

// --- /command endpoint ---

export type CommandResult =
  | { kind: 'fork'; session_id: string; source_id: string; warning?: string | null }
  | { kind: 'quality'; text: string }
  | { kind: 'undo'; undone: number }
  | { kind: 'remember'; scope: 'global' | 'project' | 'local'; text?: string }
  | { kind: 'memory_action'; text: string }
  | { kind: 'forget'; removed: string[]; text?: string }
  | { kind: 'memory'; global: string[]; project: string[]; local?: string[]; text?: string }
  | { kind: 'context'; used_tokens: number; total_messages: number; ctx_window: number; utilization: number; ctx_name: string }
  | { kind: 'compact'; diagnostic?: string; notice?: string; applied: boolean; stopped?: boolean; removed_messages: number; before_tokens: number; after_tokens: number }
  | { kind: 'whoami'; logged_in: boolean; username?: string; name?: string; email?: string }
  | { kind: 'status'; logged_in: boolean; username?: string; provider: string; model: string; working_dir: string; config_path: string; text: string }
  | { kind: 'config'; path: string; provider: string }
  | { kind: 'diff'; stat: string }
  | { kind: 'cost'; total_tokens: number; turn_count: number }
  | { kind: 'todo'; items: { status: string; content: string }[] }
  | { kind: 'error'; message: string };

export async function postCommand(body: {
  command: string;
  arg?: string;
  session_id?: string;
  working_dir?: string;
  project_hash?: string;
  provider?: string;
}): Promise<CommandResult> {
  const resp = await apiFetch('/command', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(body),
  });
  return readJson(resp);
}

export interface ModeSelection {model:string;reasoning_effort:string|null}
export interface ModeSelectionResult extends ApprovalModeResponse {
  error?: string;
  selection?: ModeSelection;
  warning?: string;
  applied_to?: 'next_chat' | 'running_chat' | 'live' | 'unchanged';
  running_unchanged?: string[];
}

export class RunningModeUnchanged extends Error {}

/** A sync request controls the named live session. Independent choices go on
 * the next /chat, or address exactly one running /chat by both ids. */
export async function postModeSelection(mode: ApprovalMode, context: {
  independent?: boolean; current_model?: ModeSelection; return_model?: ModeSelection; previous_mode?: ApprovalMode; running?: boolean;
  persist?: boolean;
  session_id?: string;
  request_id?: string;
} = {}): Promise<ModeSelectionResult> {
  const resp = await apiFetch('/approval_mode', {method:'POST', headers:{'Content-Type':'application/json',...authHeaders()}, body:JSON.stringify({mode,persist:true,...context})});
  const body = await readJson<ModeSelectionResult>(resp);
  if (context.independent && (body.running_unchanged?.length ||
      (context.running && body.ok && body.applied_to !== 'running_chat'))) {
    throw new RunningModeUnchanged(body.error);
  }
  if (!body.ok || body.applied_to === 'unchanged') throw new Error(body.error || 'live runtime rejected the mode switch');
  return body;
}
export async function postLiveMode(mode: ApprovalMode): Promise<ApprovalMode> {
  return (await postModeSelection(mode)).mode;
}

export async function getApprovalMode(sessionId?: string | null, independent = false): Promise<ApprovalMode> {
  const query = new URLSearchParams();
  if (sessionId) query.set('session_id', sessionId);
  if (independent) query.set('independent', 'true');
  const resp = await apiFetch('/approval_mode' + (query.size ? '?' + query : ''), { headers: authHeaders() });
  const body = await readJson<ModeSelectionResult>(resp);
  if (!body.ok) throw new Error(body.error || 'approval mode unavailable');
  return body.mode;
}

export class ReasoningEffortError extends ApiCallError {
  readonly activeTurn: boolean;
  constructor(message: string, activeTurn = false, status = 200, code?: string) {
    super(message, status, code);
    this.activeTurn = activeTurn;
  }
}

/** Set `reasoning_effort` for a provider endpoint. `effort` is
 *  'low' | 'medium' | 'high' | 'xhigh' | 'max' | null (clear → model default).
 *  Persists to the provider config so the next turn (live or /chat) picks it up. */
export async function postLiveReasoningEffort(
  effort: string | null,
  provider?: string,
): Promise<void> {
  const resp = await apiFetch('/live/reasoning_effort', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({
      reasoning_effort: effort,
      ...(provider ? { provider } : {}),
    }),
  });
  if (!resp.ok) {
    // Keep the domain-specific busy hint while sharing HTTP error decoding.
    const details: unknown = await resp.clone().json().catch(() => undefined);
    const activeTurn = !!details && typeof details === 'object'
      && 'active_turn' in details && details.active_turn === true;
    const error = await failure(resp);
    throw new ReasoningEffortError(error.message, activeTurn, error.status, error.code);
  }
  type EffortResponse = { ok?: boolean; error?: string; active_turn?: boolean };
  const body = await readJson<EffortResponse>(resp).catch((error: unknown): EffortResponse => {
    if (error instanceof ApiCallError) throw error;
    return {};
  });
  if (!body.ok) {
    throw new ReasoningEffortError(body.error ?? `set live reasoning effort failed: ${resp.status}`, body.active_turn === true);
  }
}

export async function postLivePermission(
  decision: PermissionDecision,
  toolName?: string,
  callId?: string,
  approvalId?: string,
  sessionId?: string | null,
  command?: string,
): Promise<{ accepted: boolean }> {
  const resp = await apiFetch('/live/permission', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({
      decision,
      command,
      tool_name: toolName,
      call_id: callId,
      approval_id: approvalId,
      ...(sessionId ? { session_id: sessionId } : {}),
    }),
  });
  return readJson(resp);
}

export interface UserInputQuestion {
  header: string;
  question: string;
  mode: 'single' | 'multiple' | 'text';
  options: { label: string; description?: string }[];
  /** Offer the "type your own answer" row (single/multiple). Absent ⇒ true. */
  custom?: boolean;
}

export interface UserInputResponseBody {
  declined: boolean;
  selected: string[];
  text: string | null;
}

export interface UserInputRequestEvent {
  type: 'user_input_request';
  request_id: number;
  /** The tool continued; this question may still be answered in the live runtime. */
  goal_question_pending?: boolean;
  /** Session correlation. Session-scoped `/live` events may also carry this field. */
  session_id?: string;
  header: string;
  question: string;
  mode: 'single' | 'multiple' | 'text';
  options: { label: string; description?: string }[];
  /// Present for a multi-question batch; the webui steps through these and posts
  /// one batched answer. Omitted for a single question (use the flat fields above).
  questions?: UserInputQuestion[];
  /// Offer the "type your own answer" row for a single question. Absent ⇒ true.
  custom?: boolean;
}

/** A structured-input wire event after Chat records which transport emitted it. */
export type RoutedUserInputRequest = UserInputRequestEvent & {
  response_transport: 'chat' | 'live';
};

export function isUserInputBatch(req: UserInputRequestEvent): boolean {
  return Array.isArray(req.questions) && req.questions.length > 0;
}

export type UserInputAnswer =
  | ({ request_id: number } & UserInputResponseBody)
  | { request_id: number; responses: UserInputResponseBody[] };

export async function postLiveUserInput(
  body: UserInputAnswer,
  sessionId?: string | null,
): Promise<{ accepted: boolean }> {
  const resp = await apiFetch('/live/user-input', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(sessionId ? { ...body, session_id: sessionId } : body),
  });
  const result = await readJson(resp) as { accepted: boolean; error?: string };
  if (!result.accepted) {
    throw new Error(result.error ?? 'live runtime did not accept the user input answer');
  }
  return result;
}

/** `sessionId` names the conversation that raised the intervention: with
 *  several live at once, an unscoped resolution lands on the terminal's. */
export async function postLivePolicyInterventionResolution(
  interventionId: number,
  action: Exclude<PolicyRecoveryAction, 'view_safe_instructions'>,
  sessionId?: string | null,
): Promise<{ accepted: boolean }> {
  const resp = await apiFetch('/live/policy-intervention', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({
      intervention_id: interventionId,
      action,
      ...(sessionId ? { session_id: sessionId } : {}),
    }),
  });
  const result = await readJson(resp) as { accepted: boolean; error?: string };
  if (!result.accepted) {
    throw new Error(result.error ?? 'live runtime did not accept the policy intervention resolution');
  }
  return result;
}

export async function postChatUserInput(
  sessionId: string,
  body: UserInputAnswer,
): Promise<{ accepted: boolean }> {
  const resp = await apiFetch('/chat/user-input', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ session_id: sessionId, ...body }),
  });
  const result = await readJson(resp) as { accepted: boolean; error?: string };
  if (!result.accepted) {
    throw new Error(result.error ?? 'chat runtime did not accept the user input answer');
  }
  return result;
}

/**
 * Answer a structured-input request through the transport that emitted it.
 * A scoped `/live` event also has a `session_id`, so endpoint selection must
 * use the explicit client-side transport marker rather than field presence.
 */
export function postUserInputAnswer(
  req: RoutedUserInputRequest,
  body: UserInputAnswer,
): Promise<{ accepted: boolean }> {
  if (req.response_transport === 'chat') {
    if (!req.session_id) {
      return Promise.reject(new Error('chat user input request is missing session_id'));
    }
    return postChatUserInput(req.session_id, body);
  }
  return postLiveUserInput(body, req.session_id);
}

// --- Git panel (source control) ---
//
// The daemon asks git on every call and caches nothing, so a refresh is just
// another `gitStatus()`. There is no second repository store on this side.

/** One changed path. `status` is git's two-character porcelain code. */
export interface GitChange {
  path: string;
  status: string;
  staged: boolean;
  unstaged: boolean;
  conflicted: boolean;
  untracked: boolean;
  /** Source path of a rename / copy. */
  orig_path?: string;
}

/** A configured remote. Never carries userinfo. */
export interface GitRemote {
  name: string;
  url: string;
}

export interface GitStatus {
  repo: boolean;
  root?: string | null;
  /** The directory to which init and clone apply when there is no repository. */
  working_dir?: string;
  branch: string;
  upstream: string;
  ahead: number;
  behind: number;
  has_commits: boolean;
  changes: GitChange[];
  remotes: GitRemote[];
  /** Present when `repo` is false: why (not a repository / git unavailable). */
  error?: string;
}

export type GitDiffKind = 'staged' | 'worktree' | 'untracked' | 'conflict';

export interface GitDiffResult {
  path: string;
  kind: GitDiffKind;
  patch: string;
  binary: boolean;
  truncated: boolean;
}

export interface GitCommandResult {
  output: string;
}

export interface GitInitResult extends GitCommandResult {
  root: string;
}

export interface GitCommitResult extends GitCommandResult {
  commit: string;
}

export interface GitPushResult extends GitCommandResult {
  upstream: string;
}

export interface GitCloneResult extends GitCommandResult {
  dir: string;
  root: string;
}

/** A stored credential. The token itself is never returned. */
export interface GitCredential {
  /** `https` (normal) or `http` — the latter means the token may travel in cleartext. */
  scheme: string;
  host: string;
  username: string;
}

async function postJson<T>(path: string, body?: unknown): Promise<T> {
  const resp = await apiFetch(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  return readJson<T>(resp);
}

interface GitRepoTarget {
  session_id?: string;
  expected_root: string;
}

interface GitDirectoryTarget {
  session_id?: string;
  expected_working_dir: string;
}

export async function gitStatus(sessionId?: string): Promise<GitStatus> {
  const scope = sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : '';
  const resp = await apiFetch('/git/status' + scope, { headers: authHeaders() });
  return readJson<GitStatus>(resp);
}

export async function gitDiff(path: string, kind: GitDiffKind, target: GitRepoTarget): Promise<GitDiffResult> {
  const scope = target.session_id ? `&session_id=${encodeURIComponent(target.session_id)}` : '';
  const resp = await apiFetch(`/git/diff?path=${encodeURIComponent(path)}&kind=${kind}&expected_root=${encodeURIComponent(target.expected_root)}${scope}`, {
    headers: authHeaders(),
  });
  return readJson<GitDiffResult>(resp);
}

export function gitInit(target: GitDirectoryTarget): Promise<GitInitResult> {
  return postJson<GitInitResult>('/git/init', target);
}

export function gitStage(paths: string[], target: GitRepoTarget): Promise<GitCommandResult> {
  return postJson<GitCommandResult>('/git/stage', { paths, ...target });
}

export function gitUnstage(paths: string[], target: GitRepoTarget): Promise<GitCommandResult> {
  return postJson<GitCommandResult>('/git/unstage', { paths, ...target });
}

export function gitCommit(message: string, target: GitRepoTarget): Promise<GitCommitResult> {
  return postJson<GitCommitResult>('/git/commit', { message, ...target });
}

export function gitPull(target: GitRepoTarget, remote?: string, branch?: string): Promise<GitCommandResult> {
  return postJson<GitCommandResult>('/git/pull', { remote, branch, ...target });
}

export function gitPush(target: GitRepoTarget, remote?: string, branch?: string): Promise<GitPushResult> {
  return postJson<GitPushResult>('/git/push', { remote, branch, ...target });
}

export function gitClone(url: string, dir: string | undefined, target: GitDirectoryTarget): Promise<GitCloneResult> {
  return postJson<GitCloneResult>('/git/clone', { url, dir, ...target });
}

export async function listGitCredentials(): Promise<GitCredential[]> {
  const resp = await apiFetch('/git/credentials', { headers: authHeaders() });
  const body = await readJson<{ credentials?: GitCredential[] }>(resp);
  return body.credentials ?? [];
}

export function storeGitCredential(
  host: string,
  username: string,
  token: string,
  scheme: string = 'https',
): Promise<{ success: boolean; host: string }> {
  return postJson<{ success: boolean; host: string }>('/git/credentials', {
    host,
    username,
    token,
    // git's store helper matches the stored prefix, so this is the decision that
    // lets a token be sent to a plaintext remote. Default stays `https`.
    scheme,
  });
}

export async function removeGitCredential(host: string, username: string): Promise<boolean> {
  const resp = await apiFetch(`/git/credentials/${encodeURIComponent(host)}?${new URLSearchParams({ username })}`, {
    method: 'DELETE',
    headers: authHeaders(),
  });
  const body = await readJson<{ removed?: boolean }>(resp);
  return body.removed === true;
}

/** A runtime package installed on this device — an interpreter or toolchain
 *  that is not in the APK. Android forbids executing such a package directly,
 *  so it ships as a library and runs through `pluginhost`. */
export interface PackageRecord {
  name: string;
  version: string;
  description: string;
  /** Library inside the package that the launcher loads. */
  entry: string;
  symbol: string;
  /** Command names it answers to: its own name plus aliases. */
  commands: string[];
  /** The version kept beside this one; present means a rollback is possible. */
  previous_version?: string;
  size_bytes: number;
  /** Packages this one cannot work without (the data bundle beside a provider). */
  requires?: string[];
  /** Declared requirements that are not installed: installed but not usable. */
  missing_requires?: string[];
}

export async function listPackages(): Promise<PackageRecord[]> {
  const resp = await apiFetch('/packages', { headers: authHeaders() });
  const body = await readJson<{ packages?: PackageRecord[] }>(resp);
  return body.packages ?? [];
}

/** What transcription can fall back to when the phone has no recogniser. */
export interface VoiceCapabilities {
  /** Installed package that turns audio into text, by command name. */
  plugin: string | null;
  /** A provider that offers `/audio/transcriptions`. */
  model: { provider: string; model: string } | null;
}

export async function voiceCapabilities(): Promise<VoiceCapabilities> {
  const resp = await apiFetch('/voice/capabilities', { headers: authHeaders() });
  const body = await readJson<Partial<VoiceCapabilities>>(resp);
  return { plugin: body.plugin ?? null, model: body.model ?? null };
}

export interface VoiceTranscript {
  text: string;
  engine: 'plugin' | 'model';
}

/**
 * Transcribe a recording the app just made.
 *
 * The daemon picks the engine — an installed local package first, a model
 * provider second — because only it knows what is available, and because a local
 * engine is free and private where a network call is neither. Throws the
 * daemon's own words on failure: "no transcription engine" and "the provider
 * answered 404" call for different fixes.
 */
export async function transcribeRecording(path: string): Promise<VoiceTranscript> {
  const body = await postJson<{
    success?: boolean;
    text?: string;
    engine?: string;
    error?: string;
  }>('/voice/transcribe', { path });
  if (body.success !== true || !body.text) {
    throw new Error(body.error || 'the transcription returned no text');
  }
  return { text: body.text, engine: body.engine === 'plugin' ? 'plugin' : 'model' };
}

/** Install from a URL or a local bundle path. `sha256` is verified when given. */
export async function installPackage(source: {
  url?: string;
  path?: string;
  sha256?: string;
}): Promise<PackageRecord> {
  const body = await postJson<{ package: PackageRecord }>('/packages/install', source);
  return body.package;
}

export async function removePackage(name: string): Promise<boolean> {
  const resp = await apiFetch(`/packages/${encodeURIComponent(name)}`, {
    method: 'DELETE',
    headers: authHeaders(),
  });
  const body = await readJson<{ removed?: boolean }>(resp);
  return body.removed === true;
}

/** Whether the optional helper APK (`com.atomcode.tools`) is installed.
 *
 *  It is a second APK that carries tools runtime packages cannot host — `make`
 *  spawns a compiler, and Android forbids executing anything from this app's own
 *  data directory. The tools show up on `PATH` only when that APK is present, so
 *  the panel surfaces it instead of leaving `make` unexplained. */
export interface HelperStatus {
  installed: boolean;
  /** Command names it contributed (`make`, `cc`, `tcc`). */
  tools: string[];
}

export async function listHelperStatus(): Promise<HelperStatus> {
  const resp = await apiFetch('/packages/helper', { headers: authHeaders() });
  const body = await readJson<{ installed?: boolean; tools?: string[] }>(resp);
  return { installed: body.installed === true, tools: body.tools ?? [] };
}

/** A provider APK as the market repository publishes it.
 *
 *  It is **not** a plugin: it is a second app carrying binaries that have to
 *  spawn children or run as a program (`make` runs a compiler, `zig` *is* the
 *  program), and Android forbids executing anything from this app's own data
 *  directory. Publishing it is what lets the panel offer a download instead of
 *  only an `adb install` line.
 *
 *  There is more than one: the tools helper holds `make`/`tcc`/the CLI, and zig
 *  alone is 141 MB and ships in its own APK. Go, clang and the rest would follow
 *  the same route, so the market publishes a list. */
export interface MarketHelper {
  name: string;
  /** Android package id (`com.atomcode.tools.zig`) — what install state is keyed on. */
  package?: string;
  title: string;
  summary: string;
  version: string;
  size_bytes: number;
  sha256: string;
  download_url?: string | null;
  download_path?: string | null;
}

/**
 * Download one provider APK into this app's storage.
 *
 * The daemon fetches it from the same base the plugins come from and checks the
 * published hash, then writes it where the app can find it. The returned path
 * is inside the app's own storage — installing it is still the person's
 * decision, which is why this only prepares the file.
 *
 * `name` is the provider's manifest id (or its Android package id). Omit it for
 * the first one, which is what a market with a single provider means.
 */
export async function downloadHelperApk(
  name?: string,
): Promise<{ path: string; version: string; packageId: string | null }> {
  const query = name ? `?name=${encodeURIComponent(name)}` : '';
  const resp = await apiFetch(`/packages/market/helper${query}`, { headers: authHeaders() });
  const body = await readJson<{ path?: string; version?: string; package?: string }>(resp);
  if (!body.path) throw new SaidError(pageText('net.invalid'));
  return { path: body.path, version: body.version ?? '', packageId: body.package ?? null };
}

/**
 * Swap back to the version kept beside the installed one.
 *
 * An upgrade can install cleanly and still be wrong to run, so the replaced
 * version is kept for exactly this. The swap also makes the *current* version
 * the new previous one, so a rollback can be undone by rolling back again.
 */
export async function rollbackPackage(name: string): Promise<PackageRecord> {
  const body = await postJson<{ package: PackageRecord }>(
    `/packages/${encodeURIComponent(name)}/rollback`,
  );
  return body.package;
}

/** Whether an installed package would actually run, and why not when it would not. */
export interface PackageHealth {
  name: string;
  ok: boolean;
  /** The version when healthy, the loader's complaint when broken. */
  detail: string;
}

/**
 * Probe every installed package through the launcher.
 *
 * An install can succeed and still be useless — a wrong-architecture `.so`, a
 * missing symbol, a library that needs something the phone does not have. This
 * is how the panel finds out without the person running it in a shell first.
 */
export async function listPackageHealth(): Promise<PackageHealth[]> {
  const resp = await apiFetch('/packages/health', { headers: authHeaders() });
  const body = await readJson<{ packages?: PackageHealth[] }>(resp);
  return body.packages ?? [];
}

/** A valid package bundle found on the device's local storage. */
export interface LocalPackage {
  path: string;
  name: string;
  version: string;
  description: string;
  size_bytes: number;
}

export type PackageDiscoveryEvent =
  | { type: 'progress'; directories: number; archives: number; skipped: number }
  | { type: 'found'; package: LocalPackage }
  | {
      type: 'done';
      directories: number;
      archives: number;
      skipped: number;
      truncated: boolean;
      /** False when the scan root could not be listed, so "0 packages" means
       * "not allowed to look", not "there are none". */
      root_readable?: boolean;
    }
  | { type: 'error'; message: string };

/**
 * Scan local storage for valid runtime-package bundles.
 *
 * Results arrive one at a time because a full phone-storage scan can be slow.
 * Aborting the signal closes the stream and stops the daemon's directory walk.
 */
export async function discoverLocalPackages(
  onEvent: (event: PackageDiscoveryEvent) => void,
  signal?: AbortSignal,
): Promise<void> {
  const resp = await apiFetch('/packages/discover/stream', {
    headers: authHeaders(),
    signal,
  });
  if (!resp.ok) throw await failure(resp);
  const reader = resp.body!.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  let finished = false;
  let streamError: string | null = null;

  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    buffer += decoder.decode(value, { stream: true });
    const parts = buffer.split('\n\n');
    buffer = parts.pop() ?? '';
    for (const part of parts) {
      const line = part.split('\n').find((candidate) => candidate.startsWith('data:'));
      if (!line) continue;
      const json = line.slice('data:'.length).trim();
      if (!json) continue;
      let event: PackageDiscoveryEvent;
      try {
        event = JSON.parse(json) as PackageDiscoveryEvent;
      } catch {
        continue;
      }
      onEvent(event);
      if (event.type === 'done') finished = true;
      if (event.type === 'error') streamError = event.message;
    }
  }

  if (streamError) throw new Error(streamError);
  if (!finished) throw new SaidError(pageText('net.invalid'));
}

/** One event on the install progress stream. */
export interface PackageProgress {
  type: 'progress' | 'done' | 'error';
  /** Which step is running: fetch the bytes, check the hash, unpack, link. */
  stage?: 'download' | 'verify' | 'unpack' | 'link';
  received?: number;
  total?: number;
  files?: number;
  message?: string;
  package?: PackageRecord;
}

/**
 * Install while reporting progress.
 *
 * A 47 MB bundle takes long enough that a motionless button reads as a hang, so
 * the panel subscribes to the daemon's event stream instead of awaiting one
 * response. The stream always ends with exactly one `done` or `error`.
 */
export async function installPackageStreaming(
  source: { url?: string; path?: string; sha256?: string },
  onEvent: (event: PackageProgress) => void,
  signal?: AbortSignal,
): Promise<PackageRecord> {
  const resp = await apiFetch('/packages/install/stream', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify(source),
    signal,
  });
  if (!resp.ok) {
    throw await failure(resp);
  }

  const reader = resp.body!.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  let installed: PackageRecord | null = null;
  let streamError: string | null = null;

  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    buffer += decoder.decode(value, { stream: true });
    // SSE frames are separated by a blank line; the tail may be incomplete.
    const parts = buffer.split('\n\n');
    buffer = parts.pop() ?? '';
    for (const part of parts) {
      const line = part.split('\n').find((candidate) => candidate.startsWith('data:'));
      if (!line) continue;
      const json = line.slice('data:'.length).trim();
      if (!json) continue;
      let event: PackageProgress;
      try {
        event = JSON.parse(json) as PackageProgress;
      } catch {
        continue; // keepalive comment or partial frame
      }
      onEvent(event);
      if (event.type === 'done' && event.package) installed = event.package;
      if (event.type === 'error') streamError = event.message ?? 'install failed';
    }
  }

  if (streamError) throw new Error(streamError);
  if (!installed) throw new SaidError(pageText('net.invalid'));
  return installed;
}

/** Runtime data that outlived its package. */
export interface RuntimeLeftover {
  name: string;
  path: string;
  bytes: number;
}

export interface LeftoverReport {
  leftovers: RuntimeLeftover[];
  totalBytes: number;
}

/** What an uninstalled runtime left behind (`python-packages`, `.local`).
 *
 *  The daemon reports these only when no interpreter is installed any more —
 *  while one is, those directories are live and worth their space. */
export async function listLeftovers(): Promise<LeftoverReport> {
  const resp = await apiFetch('/packages/leftovers', { headers: authHeaders() });
  const body = await readJson<{ leftovers?: RuntimeLeftover[]; total_bytes?: number }>(resp);
  return { leftovers: body.leftovers ?? [], totalBytes: body.total_bytes ?? 0 };
}

/** Delete those leftovers. Returns the bytes actually reclaimed. */
export async function cleanLeftovers(): Promise<number> {
  const resp = await apiFetch('/packages/leftovers', {
    method: 'DELETE',
    headers: authHeaders(),
  });
  const body = await readJson<{ freed_bytes?: number }>(resp);
  return body.freed_bytes ?? 0;
}

/** One sidebar section of the plugin market. */
export interface MarketCategory {
  id: string;
  title: string;
  blurb?: string;
}

/** One plugin as the market repository describes it.
 *
 *  `download_url` and `download_path` are resolved by the daemon from the
 *  entry's `artifact` field, so this page never has to know whether the bundle
 *  lives in Git LFS, a release asset or an object store. */
/** 市场里的一个具体版本（可装回旧版）。 */
export interface MarketPluginVersion {
  version: string;
  size_bytes: number;
  sha256: string;
  download_url?: string | null;
  download_path?: string | null;
}

export interface MarketPlugin {
  name: string;
  title: string;
  summary: string;
  category: string;
  tags: string[];
  version: string;
  size_bytes: number;
  sha256: string;
  artifact_kind?: string;
  download_url?: string | null;
  download_path?: string | null;
  /** 全部可装版本，最新的在最后；老仓库可能没有这一项。 */
  versions?: MarketPluginVersion[];
  installed: boolean;
  installed_version?: string | null;
}

export interface MarketIndex {
  success: boolean;
  error?: string;
  hint?: string;
  base?: string;
  default_base?: string | null;
  storage?: string;
  generated_at?: string;
  from_cache?: boolean;
  categories: MarketCategory[];
  plugins: MarketPlugin[];
  /** The first provider APK, when the repository publishes one (old servers). */
  helper?: MarketHelper | null;
  /** Every provider APK the repository publishes, in publication order. */
  helpers?: MarketHelper[];
}

/** The market index, from the separate plugin repository.
 *
 *  `refresh` skips the daemon's cache — the person pressed the refresh button. */
export async function listMarket(refresh = false): Promise<MarketIndex> {
  const query = refresh ? '?refresh=1' : '';
  const resp = await apiFetch(`/packages/market${query}`, { headers: authHeaders() });
  const body = await readJson<Partial<MarketIndex>>(resp);
  return {
    success: body.success ?? false,
    error: body.error,
    hint: body.hint,
    base: body.base,
    default_base: body.default_base,
    storage: body.storage,
    generated_at: body.generated_at,
    from_cache: body.from_cache,
    categories: body.categories ?? [],
    plugins: body.plugins ?? [],
    helper: body.helper ?? null,
    helpers: body.helpers ?? (body.helper ? [body.helper] : []),
  };
}

/** Point the market at another repository (or a local directory).
 *
 *  Written into `config.toml`'s `[market] base` by the daemon, so it survives a
 *  restart — that is the whole reason this is not just frontend state. */
export async function setMarketBase(base: string): Promise<{ success: boolean; error?: string }> {
  const resp = await apiFetch('/packages/market/config', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...authHeaders() },
    body: JSON.stringify({ base }),
  });
  const body = await readJson<{ success?: boolean; error?: string }>(resp);
  return { success: body.success ?? false, error: body.error };
}

// User-driven workspace pane. These calls never invoke an agent.
export async function workbenchRequest<T>(path: string, body?: unknown, method?: string): Promise<T> {
  const url = '/workbench/' + path;
  // Terminal polling has its own lifecycle. Never replay edits, Git actions or terminal input.
  const read = body === undefined && (!method || method === 'GET') && !path.startsWith('terminals/');
  const response = read ? await startupRead(url, { headers: authHeaders() }) : await apiFetch(url, {
    method: method || (body === undefined ? 'GET' : 'POST'),
    headers: { ...authHeaders(), ...(body === undefined ? {} : { 'Content-Type': 'application/json' }) },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  if (response.status === 204) return undefined as T;
  return readJson<T>(response);
}
export async function workbenchPreview(session: string, path: string, signal?: AbortSignal): Promise<Blob> {
  const response = await startupRead('/workbench/preview?' + new URLSearchParams({ session_id: session, path }), { headers: authHeaders(), signal });
  if (!response.ok) throw await failure(response);
  return response.blob();
}

/** One `git status` row as the daemon reports it; the single wire shape shared
 *  by the Git panel, the file viewer and the commit-detail view. */
export type Change = {
  path: string;
  original?: string | null;
  index: string;
  worktree: string;
  stats?: { additions: number; deletions: number } | null;
};

/** A file a Git action should touch. `original` carries a rename source;
 *  `untracked` records the status displayed before a discard. */
export type GitPathSelection = {
  path: string;
  original?: string | null;
  untracked?: boolean;
};

export type GitBranchList = {
  current: string | null;
  branches: { name: string; current: boolean }[];
  detached: boolean;
};

export type GitLogEntry = {
  hash: string;
  short: string;
  author: string;
  /** Unix seconds. */
  at: number;
  subject: string;
};

export type GitCommitDetail = { files: Change[]; diff: string };

function gitAction(session: string, action: string, body: Record<string, unknown>) {
  return workbenchRequest<{ ok: boolean }>(`git/${action}`, { session_id: session, ...body });
}

export function stageGitPaths(session: string, paths: GitPathSelection[], all = false) {
  return gitAction(session, 'stage', { paths, all });
}
export function unstageGitPaths(session: string, paths: GitPathSelection[], all = false) {
  return gitAction(session, 'unstage', { paths, all });
}
export function discardGitPaths(session: string, paths: GitPathSelection[], all = false) {
  return gitAction(session, 'discard', { paths, all });
}
export function commitGitStaged(session: string, message: string, amend = false) {
  return workbenchRequest<{ ok: boolean; hash?: string | null }>('git/commit', { session_id: session, message, amend });
}
export async function readGitBranches(session: string): Promise<GitBranchList> {
  return workbenchRequest<GitBranchList>('git/branches?' + new URLSearchParams({ session_id: session }));
}
export function switchGitBranch(session: string, name: string, create = false) {
  return gitAction(session, 'branch', { name, create });
}
export async function readGitLog(session: string, limit = 30): Promise<GitLogEntry[]> {
  // The daemon rejects anything outside 1–100. A finite override is clamped
  // into that window (0 becomes 1, not the default page); only a non-finite
  // value falls back to the default.
  const bounded = Number.isFinite(limit) ? Math.min(100, Math.max(1, Math.trunc(limit))) : 30;
  return workbenchRequest<GitLogEntry[]>('git/log?' + new URLSearchParams({ session_id: session, limit: String(bounded) }));
}
export async function readGitCommit(session: string, rev: string): Promise<GitCommitDetail> {
  return workbenchRequest<GitCommitDetail>('git/commit-diff?' + new URLSearchParams({ session_id: session, rev }));
}

/** Explicit raw upload: no text decoding, base64 or model echo. */
export async function importPatchFile(session: string, file: File, signal?: AbortSignal): Promise<string> {
  if (file.size > 8 * 1024 * 1024) throw new ApiCallError(httpFailureText(413), 413);
  const response = await apiFetch('/live/patch?' + new URLSearchParams({ session_id: session }), {
    method: 'POST', headers: {...authHeaders(), 'Content-Type':'application/octet-stream'}, body: file, signal,
  });
  const value = await readJson<{ reference?: unknown }>(response);
  if (typeof value.reference !== 'string') throw new SaidError(pageText('net.invalid'));
  return value.reference;
}

export interface PluginCommand { name: string; description: string; usage?: string; instance: string; definitionId?: string; acceptsAttachments?: boolean }

export async function listPluginCommands(session: string, signal: AbortSignal, sync: boolean, menuId?:string | null): Promise<PluginCommand[]> {
  const query = new URLSearchParams({session_id:session});
  if (!sync) query.set('target','chat');
  if (menuId) query.set('menu_id',menuId);
  const response = await apiFetch('/live/plugin-commands?' + query, {headers: authHeaders(), signal});
  return readJson<PluginCommand[]>(response);
}

export async function openPluginCommandMenu(session: string, approvalMode: ApprovalMode, signal:AbortSignal): Promise<{menu_id: string | null; commands: PluginCommand[]}> {
  const response = await apiFetch('/chat/plugin-command-menu', {method:'POST', headers:{...authHeaders(), 'Content-Type':'application/json'}, body:JSON.stringify({session_id:session, approval_mode:approvalMode}), signal});
  return readJson(response);
}

export async function closePluginCommandMenu(session: string, menu: string, signal?:AbortSignal): Promise<void> {
  await apiFetch('/chat/plugin-command-menu', {method:'DELETE', headers:{...authHeaders(), 'Content-Type':'application/json'}, body:JSON.stringify({session_id:session, menu_id:menu}), signal});
}

export type MenuApproval = {type:'approval'; approval_id:string; tool_name:string; reason:string; call_id:string; arguments:string};
export type MenuPrompt = MenuApproval | {type:'question'; approval_id:string; request_id:number; payload:Omit<UserInputRequestEvent,'type'|'request_id'>};
type MenuInteractionEvent = MenuPrompt | {type:'resolved'; approval_id:string};
type MenuEvent = MenuInteractionEvent | {type:'result'; text:string} | {type:'error'; error:string};

export async function answerMenuPrompt(session:string, menu:string, approval:string, reply:{allow:boolean} | {question:UserInputAnswer}):Promise<boolean> {
  const response = await apiFetch('/chat/plugin-command-menu/answer', {
    method:'POST', headers:{...authHeaders(), 'Content-Type':'application/json'},
    body:JSON.stringify({session_id:session,menu_id:menu,approval_id:approval,...reply}),
  });
  if (response.status === 409) return false;
  return (await readJson<{accepted:boolean}>(response)).accepted;
}

export async function runPluginCommand(session: string, command: PluginCommand, args: string, sync: boolean, menu?: string, interaction?: {signal:AbortSignal; onEvent:(event:MenuInteractionEvent)=>void}, images:readonly ImageData[] = []): Promise<string> {
  const response = await apiFetch('/live/plugin-commands', {
    method: 'POST', headers: {...authHeaders(), 'Content-Type':'application/json'},
    signal:interaction?.signal,
    body: JSON.stringify({...(sync ? {} : {target: 'chat'}), interactive: Boolean(interaction), menu_id: menu, session_id: session, name: command.name, instance: command.instance, args,
      ...(images.length && {submittedAttachments:images.map(image => ({type:'image',mediaType:image.media_type,data:image.data}))})}),
  });
  if (interaction) {
    let result: string | undefined;
    await readEventStream<MenuEvent>(response, event => {
      if (event.type === 'error') throw new Error(event.error);
      if (event.type === 'result') result = event.text;
      else interaction.onEvent(event);
    }, {signal:interaction.signal});
    if (result === undefined) throw new ApiStreamInterruptedError();
    return result;
  }
  return (await readJson<{text: string}>(response)).text;
}

export interface TaskSpecItem { seq:number; turn:number; at:number; bytes:number; preview:string; pinned:boolean }
export interface TaskSpecView { session_id?:string; items?:TaskSpecItem[]; next_before?:number|null; pinned_count?:number; pinned_bytes:number; budget_bytes:number; seq?:number; text?:string; pinned?:boolean; bytes?:number }
/** Explicit user action; the server validates bound session and idle mutations. */
export async function taskSpecs(sessionId:string,args:string,signal?:AbortSignal):Promise<TaskSpecView> {
  const response=await apiFetch('/live/spec',{method:'POST',headers:{...authHeaders(),'Content-Type':'application/json'},body:JSON.stringify({session_id:sessionId,args}),signal});
  return readJson<TaskSpecView>(response);
}

export async function getModelCards(): Promise<import('./lib/modelCards').ModelCards> {
  const response = await apiFetch('/model-cards', { headers: authHeaders() });
  return readJson(response);
}

export interface PersonaInfo { source: string; appended: boolean | null; text: string }
/** Inspect only the bound session; never switches the live runtime. */
export async function getLivePersona(sessionId: string): Promise<{persona: PersonaInfo | null}> {
  const response = await apiFetch('/live/persona', {
    method: 'POST', headers: {...authHeaders(), 'Content-Type':'application/json'},
    body: JSON.stringify({session_id: sessionId}),
  });
  return readJson<{persona: PersonaInfo | null}>(response);
}

export interface FollowUpView { prompt: string | null; current_task: boolean; new_session?: unknown; execution_id?: string | null }
export async function getTurnRecap(sessionId: string, turnId: number): Promise<string | null> {
  const response = await apiFetch('/chat/recap', {
    method: 'POST',
    headers: { ...authHeaders(), 'Content-Type': 'application/json' },
    body: JSON.stringify({ session_id: sessionId, turn_id: turnId }),
  });
  return (await readJson<{ text: string | null }>(response)).text;
}

export async function followUp(sessionId: string, args: string): Promise<FollowUpView> {
  const response = await apiFetch('/live/followup', {
    method:'POST', headers:{...authHeaders(),'Content-Type':'application/json'},
    body:JSON.stringify({session_id:sessionId,args}),
  });
  return readJson<FollowUpView>(response);
}

export interface ModeBinding { model?: string; reasoning_effort?: string }
export interface ModeBindings { plan: ModeBinding; build: ModeBinding }
export interface ModeModelsInfo { bindings: ModeBindings; models: Array<{id:string;label:string;effort_levels:string[]}>; reasoning_effort_levels: string[] }
export async function getModeModels(): Promise<ModeModelsInfo> {
  return readJson(await apiFetch('/config/modes',{headers:authHeaders()}));
}
export async function saveModeModels(bindings: ModeBindings): Promise<ModeModelsInfo> {
  return readJson(await apiFetch('/config/modes',{method:'POST',headers:{...authHeaders(),'Content-Type':'application/json'},body:JSON.stringify(bindings)}));
}

export interface HookEntry {
  id: string; name: string; event: string; matcher: string | null; command: string;
  timeout_ms: number; source: string; scope: string; disabled: boolean; testable: boolean; args?: string[];
  required_approval?: boolean;
}
export interface HookCatalogue {
  cwd: string;
  files: Array<{ scope: string; path: string; status: { status: string; error?: string; hooks?: number; disabled?: number; unknown_events?: string[] } }>;
  plugins: Array<{ plugin: string; trusted: boolean; invalid: boolean; hooks: number; events: string[] }>;
  items: HookEntry[];
}
export interface HookTestResult { completed: boolean; exit_code: number | null; stdout: string; stderr: string }
export async function getHooks(signal?: AbortSignal): Promise<HookCatalogue> {
  const value = await readJson<HookCatalogue>(await apiFetch('/hooks', { headers: authHeaders(), signal }));
  if (!value || typeof value.cwd !== 'string' || !Array.isArray(value.items) || !Array.isArray(value.files) || !Array.isArray(value.plugins)) throw new SaidError(pageText('net.invalid'));
  return value;
}
export async function testHook(id: string): Promise<{ item: HookEntry; result: HookTestResult }> {
  return readJson(await apiFetch('/hooks/test', { method: 'POST', headers: {...authHeaders(), 'Content-Type':'application/json'}, body:JSON.stringify({id}) }));
}

export interface DshPackage { name: string; installed_digest: string | null; trusted_digest: string | null; model_allowed: boolean; has_web_client: boolean; missing_runtime: boolean; trusted: boolean; error: string | null; runtime: string[] }

export interface DshMarketTarget { name: string; version: string; spec: string; registry: string | null }
export async function readDshIndex(url: string): Promise<DshMarketTarget[]> {
  return readJson(await apiFetch('/plugins/dsh/index', {
    method: 'POST', headers: {...authHeaders(), 'Content-Type':'application/json'}, body: JSON.stringify({url}),
  }));
}
export async function listDshPackages(): Promise<DshPackage[]> {
  return readJson(await apiFetch('/plugins/dsh', { headers: authHeaders() }));
}
export interface DshBrowserModules {
  generation?: string;
  modules: { name: string; source: string; digest?: string }[];
  script: string;
  style: string;
}

export async function callDshBrowserCommand(binding: {session:string; generation:string; packageName:string; digest:string}, action:unknown, signal:AbortSignal) {
  const res = await apiFetch('/plugins/dsh/browser/command',{
    method:'POST', headers:{...authHeaders(),'Content-Type':'application/json'}, signal,
    body:JSON.stringify({...binding,action}),
  });
  return readJson<unknown>(res);
}

export async function openDshCommandHistory(binding: Parameters<typeof callDshBrowserCommand>[0], query: {
  operation:'page'|'follow'; maxMessages?:number; beforeSeq?:number; throughSeq?:number;
  turnWindow?:{minMessages:number; minTurns:number};
}, signal:AbortSignal) {
  const response = await apiFetch('/plugins/dsh/browser/session',{
    method:'POST',headers:{...authHeaders(),'Content-Type':'application/json'},signal,
    body:JSON.stringify({...query,...binding}),
  });
  if (!response.ok) throw await failure(response);
  return response;
}

export async function openDshRoute(request: {session:string; generation:string; packageName:string; digest:string; method:string; path:string; headers:[string,string][]; body?:string}, signal:AbortSignal) {
  const response = await apiFetch('/plugins/dsh/browser/exchange', {
    method:'POST', headers:{...authHeaders(), 'Content-Type':'application/json'}, body:JSON.stringify(request), signal,
  });
  if (!response.ok) throw await failure(response);
  return response;
}

export async function fetchDshBrowserModules(session: string, signal: AbortSignal): Promise<DshBrowserModules> {
  return readJson(await apiFetch('/plugins/dsh/browser?session=' + encodeURIComponent(session), {
    signal, headers: authHeaders(), cache: 'no-store',
  }));
}
export async function installDshRuntime(): Promise<void> {
  const response = await apiFetch('/plugins/dsh/runtime', {
    method: 'POST', headers: {...authHeaders(), 'Content-Type':'application/json'}, body: 'null',
  });
  if (!response.ok) throw await failure(response);
  window.dispatchEvent(new Event('dsh-packages-changed'));
}

export async function changeDshModelAccess(row: DshPackage): Promise<void> {
  return postDshChange({operation:row.model_allowed ? 'deny-model' : 'allow-model', package:row.name, digest:row.trusted_digest});
}

export async function trustDshPackage(row: DshPackage): Promise<void> {
  if (!row.installed_digest) throw new SaidError(pageText('net.invalid'));
  return postDshChange({ operation: 'trust', package: row.name, digest: row.installed_digest });
}

export async function changeDshPackage(operation: 'install' | 'uninstall' | 'untrust', name: string, approvedBuilds: string[] = [], registry?: string): Promise<void> {
  return postDshChange({ operation, package: name, approved_builds: approvedBuilds, registry });
}

async function postDshChange(change: object): Promise<void> {
  const response = await apiFetch('/plugins/dsh', {
    method: 'POST', headers: {...authHeaders(), 'Content-Type':'application/json'},
    body: JSON.stringify(change),
  });
  if (!response.ok) throw await failure(response);
  window.dispatchEvent(new Event('dsh-packages-changed'));
}

export interface InstalledCapabilities {
  writable: boolean;
  plugins: string[];
  commands: SkillInfo[];
}
export async function getInstalledCapabilities(): Promise<InstalledCapabilities> {
  return readJson(await apiFetch('/skills/installed', { headers: authHeaders(), cache: 'no-store' }));
}

export type CapabilityChange =
  | { action: 'import_mcp'; config: unknown }
  | { action: 'edit_mcp'; name: string; entry: unknown }
  | { action: 'toggle_mcp'; name: string; disabled: boolean; session?: string }
  | { action: 'reconnect_mcp'; name: string; session: string }
  | { action: 'add_stdio'; name: string; command: string; args: string[] }
  | { action: 'add_http'; name: string; url: string }
  | { action: 'add_skill'; name: string; description: string; body: string }
  | { action: 'remove_mcp' | 'remove_skill'; name: string };

export async function changeCapability(change: CapabilityChange): Promise<{ runtime_reloaded: boolean }> {
  return readJson(await apiFetch('/capabilities/change', {
    method: 'POST', headers: { ...authHeaders(), 'Content-Type': 'application/json' },
    body: JSON.stringify(change),
  }));
}

export interface HubItem {
  name: string;
  installed: boolean;
  category?: string;
  author?: string;
  version?: string;
  description?: string;
  zh?: string;
  verified?: boolean;
  link?: string;
}
export interface SkillHubCatalog {
  items: HubItem[];
  categories: { k: string; zh: string; en: string }[];
  writable: boolean;
}
export type HubChange = { action: 'sync' } | { action: 'install' | 'uninstall' | 'update'; name: string };

export async function getSkillHub(): Promise<SkillHubCatalog> {
  return readJson(await apiFetch('/skills/market', { headers: authHeaders(), cache: 'no-store' }));
}

export async function changeSkillHub(change: HubChange): Promise<{ runtime_reloaded: boolean }> {
  return readJson(await apiFetch('/skills/market', {
    method: 'POST', headers: { ...authHeaders(), 'Content-Type': 'application/json' },
    body: JSON.stringify(change),
  }));
}
