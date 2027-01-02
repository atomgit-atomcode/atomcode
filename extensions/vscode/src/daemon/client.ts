import * as fs from 'fs';
import * as http from 'http';
import { atomcodeHome } from '../paths';
import * as path from 'path';
import {
  ChatRequest,
  ChatStreamCallbacks,
  ApprovalMode,
  ApprovalModeResponse,
  AuthStatusResponse,
  ConfigResponse,
  ChatEvent,
  CodingPlanSetupResponse,
  CreateProviderRequest,
  HealthResponse,
  LoginPollResponse,
  LoginStartResponse,
  ModelInfo,
  PatchProviderRequest,
  PatchThinkingRequest,
  PermissionDecision,
  PermissionDecisionResponse,
  UserInputAnswerResponse,
  SteerRequest,
  SteerResponse,
  ProjectState,
  ProviderInfo,
  ProvidersResponse,
  SessionMeta,
  SessionDetail,
  CreateSessionResponse,
  ChangeDirResponse,
  SkillInfo,
  AppendSessionMessagesRequest,
  AppendSessionMessagesResponse,
  CueCompletionRequest,
  CueCompletionResponse,
} from './types';

/**
 * Read the local daemon token from `<atomcodeHome()>/daemon-<port>.json`.
 * Returns the token string if present, or `undefined` on any error (file
 * absent, malformed JSON, empty/missing token field).
 */
export function readDaemonToken(port: number): string | undefined {
  try {
    const raw = fs.readFileSync(path.join(atomcodeHome(), `daemon-${port}.json`), 'utf-8');
    const info = JSON.parse(raw) as { token?: string };
    return info.token && info.token.length > 0 ? info.token : undefined;
  } catch {
    return undefined;
  }
}

const REST_TIMEOUT = 30000;
// The daemon owns the CUE deadline (up to 120 s). Allow time for its response
// to reach the editor, but keep a backstop for an unresponsive daemon.
const CUE_TRANSPORT_TIMEOUT = 125000;

/** Said in English here; the chat provider shows it in the editor's language. */
export const REQUEST_BODY_TOO_LARGE_MESSAGE =
  'The message is too large to send. Compress the images, attach fewer files or shorten the message, then try again.';

export function formatDaemonHttpError(statusCode: number | undefined, raw: string): string {
  let message = raw;
  try {
    const parsed = JSON.parse(raw) as { error?: string; message?: string };
    message = parsed.error || parsed.message || raw;
  } catch {
    // Keep the daemon's plain-text response.
  }

  if (
    statusCode === 413
    || message.includes('Failed to buffer the request body')
    || message.includes('length limit exceeded')
  ) {
    return REQUEST_BODY_TOO_LARGE_MESSAGE;
  }

  return message;
}

/**
 * The session id when a runtime refused it because another client holds the
 * lease — a session open in the terminal (or the other IDE) cannot be driven
 * from here at the same time. Returns null for every other message.
 */
export function sessionInUseId(message: string): string | null {
  // The daemon words this in its own language; an older one in older words.
  const match = /session\s+"?([0-9A-Za-z_-]+)"?\s+is already in use (?:by another runtime|in another window or editor)/.exec(message)
    ?? /会话\s+"?([0-9A-Za-z_-]+)"?\s+(?:已被另一个运行环境使用|已在另一个窗口或编辑器中打开)/.exec(message);
  return match ? match[1] : null;
}

export function classifyDaemonStreamError(
  message: string,
  requestAborted: boolean,
): { type: 'stopped' } | { type: 'error'; message: string } {
  if (requestAborted || message === 'aborted') {
    return { type: 'stopped' };
  }
  return { type: 'error', message: `Stream error: ${message}` };
}

export class DaemonHttpError extends Error {
  constructor(
    public readonly statusCode: number | undefined,
    public readonly code: string | undefined,
    public readonly retryable: boolean,
    message: string,
  ) {
    super(message);
    this.name = 'DaemonHttpError';
  }
}

export class DaemonClient {
  private baseUrl: string;
  private host: string;
  private port: number;
  /** Called when an idempotent GET fails with ECONNREFUSED; successful restart permits one GET retry. */
  public onConnectionLost?: () => Promise<boolean>;
  /** Cached daemon token. `undefined` means "not read yet" — kept re-reading
   * until the daemon has written its file — and is invalidated on a 401 so a
   * restarted daemon's fresh token is picked up. Avoids a disk read per request. */
  private cachedToken: string | undefined;
  private connectionRevision = 0;

  constructor(port: number) {
    this.port = port;
    this.host = '127.0.0.1';
    this.baseUrl = `http://${this.host}:${this.port}`;
  }

  getPort(): number { return this.port; }

  /** Changing endpoint must never carry the previous daemon's credential with it. */
  setPort(port: number): void {
    if (this.port === port) return;
    this.port = port;
    this.connectionRevision++;
    this.baseUrl = `http://${this.host}:${port}`;
    this.invalidateToken();
  }

  /** Daemon token, read from disk once and cached. Re-reads while absent. */
  private token(): string | undefined {
    if (this.cachedToken === undefined) {
      this.cachedToken = readDaemonToken(this.port);
    }
    return this.cachedToken;
  }

  /** Drop the cached token so the next request re-reads it from disk. */
  private invalidateToken(): void {
    this.cachedToken = undefined;
  }

  // ── REST helpers ──────────────────────────────────────────────

  private request<T>(method: string, path: string, body?: unknown, timeout?: number, signal?: AbortSignal): Promise<T> {
    const revision = this.connectionRevision;
    return this.requestOnce<T>(method, path, body, timeout, signal).catch(async (err) => {
      if (signal?.aborted) throw err;
      if (revision !== this.connectionRevision) {
        throw new Error('AtomCode daemon endpoint changed; retry the operation.');
      }
      // Stale token (daemon restarted → new token, or file not yet read): a 401
      // is rejected by the auth middleware BEFORE the handler runs, so replaying
      // is safe for any method. Invalidate the cache and retry once.
      if (err instanceof DaemonHttpError && err.statusCode === 401) {
        this.invalidateToken();
        return this.requestOnce<T>(method, path, body, timeout, signal);
      }
      // Restart/retry only idempotent reads. Replaying POST/PATCH/DELETE after
      // process replacement can duplicate work or reuse daemon-owned stale IDs.
      if (method === 'GET'
          && err instanceof Error && err.message === 'Daemon not running'
          && this.onConnectionLost
          && path !== '/health' && path !== '/shutdown') {
        const restarted = await this.onConnectionLost();
        if (restarted) {
          return this.requestOnce<T>(method, path, body, timeout, signal);
        }
      }
      throw err;
    });
  }

  private requestOnce<T>(method: string, path: string, body?: unknown, timeout = REST_TIMEOUT, signal?: AbortSignal): Promise<T> {
    return new Promise((resolve, reject) => {
      signal?.throwIfAborted();
      const payload = body ? JSON.stringify(body) : undefined;
      const token = this.token();
      const options: http.RequestOptions = {
        hostname: this.host,
        port: this.port,
        path,
        method,
        headers: {
          'Content-Type': 'application/json',
          'X-AtomCode-Client': 'vscode',
          ...(token ? { Authorization: `Bearer ${token}` } : {}),
          ...(payload ? { 'Content-Length': Buffer.byteLength(payload) } : {}),
        },
        timeout,
        signal: path === '/health' ? AbortSignal.timeout(timeout) : signal,
      };

      const req = http.request(options, (res) => {
        const chunks: Buffer[] = [];
        res.on('error', reject);
        res.on('data', (chunk: Buffer) => chunks.push(chunk));
        res.on('end', () => {
          const raw = Buffer.concat(chunks).toString('utf-8');
          const statusCode = res.statusCode;
          if (!statusCode || statusCode >= 400) {
            let parsed: { code?: string; retryable?: boolean } = {};
            try {
              parsed = JSON.parse(raw) as { code?: string; retryable?: boolean };
            } catch {
              // Preserve plain-text errors from older daemons.
            }
            reject(new DaemonHttpError(
              statusCode,
              parsed.code,
              parsed.retryable ?? (statusCode === undefined || statusCode >= 500),
              `HTTP ${statusCode}: ${this.errorMessage(statusCode, raw)}`,
            ));
            return;
          }
          try {
            resolve(JSON.parse(raw) as T);
          } catch {
            reject(new Error(`Invalid JSON response: ${raw}`));
          }
        });
      });

      req.on('timeout', () => {
        req.destroy();
        reject(new Error('Request timed out'));
      });

      req.on('error', (err: NodeJS.ErrnoException) => {
        if (err.code === 'ECONNREFUSED') {
          reject(new Error('Daemon not running'));
        } else {
          reject(err);
        }
      });

      if (payload) {
        req.write(payload);
      }
      req.end();
    });
  }

  private get<T>(path: string): Promise<T> {
    return this.request<T>('GET', path);
  }

  private post<T>(path: string, body?: unknown): Promise<T> {
    return this.request<T>('POST', path, body);
  }

  private patch<T>(path: string, body?: unknown): Promise<T> {
    return this.request<T>('PATCH', path, body);
  }

  private delete<T>(path: string): Promise<T> {
    return this.request<T>('DELETE', path);
  }

  private errorMessage(statusCode: number | undefined, raw: string): string {
    return formatDaemonHttpError(statusCode, raw);
  }

  // ── Health ────────────────────────────────────────────────────

  async isRunning(): Promise<boolean> {
    try {
      await this.health();
      return true;
    } catch {
      return false;
    }
  }

  health(): Promise<HealthResponse> {
    return this.requestOnce<HealthResponse>('GET', '/health', undefined, 1000).then((health) => {
      if (!health || health.service !== 'atomcode-daemon' || typeof health.version !== 'string') {
        throw new Error('The service on this port is not an AtomCode daemon');
      }
      return health;
    });
  }

  // ── Shutdown ───────────────────────────────────────────────────

  shutdown(): Promise<{ success: boolean }> {
    return this.post<{ success: boolean }>('/shutdown');
  }

  // ── Project ───────────────────────────────────────────────────

  getProject(): Promise<ProjectState> {
    return this.get<ProjectState>('/project');
  }

  changeDir(dir: string): Promise<ChangeDirResponse> {
    return this.post<ChangeDirResponse>('/cd', { path: dir });
  }

  // ── Models ────────────────────────────────────────────────────

  listModels(): Promise<ModelInfo[]> {
    return this.get<ModelInfo[]>('/models');
  }

  setReasoningEffort(provider: string, effort: string | null): Promise<{ ok: boolean }> {
    return this.post<{ ok: boolean }>('/live/reasoning_effort', {
      provider,
      reasoning_effort: effort,
    });
  }

  /** The configured mode. Without `independent` it would be the one last chosen in
   * any window or terminal this daemon serves, Auto included. */
  getApprovalMode(): Promise<ApprovalModeResponse> {
    return this.get<ApprovalModeResponse>('/approval_mode?independent=true');
  }

  /** `runningSessions`: this window's turns in flight, which switch as well. */
  setApprovalMode(mode: ApprovalMode, runningSessions: string[] = []): Promise<ApprovalModeResponse> {
    return this.post<ApprovalModeResponse>('/approval_mode', {
      mode,
      ...(runningSessions.length ? { running_sessions: runningSessions } : {}),
    });
  }

  sendPermissionDecision(
    sessionId: string,
    decision: PermissionDecision,
    toolName?: string,
    callId?: string,
    approvalId?: string,
  ): Promise<PermissionDecisionResponse> {
    return this.post<PermissionDecisionResponse>('/chat/permission', {
      session_id: sessionId,
      decision,
      call_id: callId,
      approval_id: approvalId,
      ...(toolName ? { tool_name: toolName } : {}),
    });
  }

  /** Send a message into the turn the session is running. It never starts one. */
  steer(request: SteerRequest): Promise<SteerResponse> {
    return this.post<SteerResponse>('/chat/steer', request);
  }

  sendUserInputAnswer(
    sessionId: string,
    answer: {
      requestId: number;
      declined?: boolean;
      selected?: string[];
      text?: string | null;
      /** Multi-question batch: one response per sub-question; the daemon answers `{ "responses": [...] }`. */
      responses?: Array<{ declined: boolean; selected: string[]; text: string | null }>;
    },
  ): Promise<UserInputAnswerResponse> {
    return this.post<UserInputAnswerResponse>('/chat/user-input', {
      session_id: sessionId,
      request_id: answer.requestId,
      declined: answer.declined ?? false,
      selected: answer.selected ?? [],
      text: answer.text ?? null,
      ...(answer.responses ? { responses: answer.responses } : {}),
    });
  }

  // ── Skills ───────────────────────────────────────────────────

  listSkills(): Promise<SkillInfo[]> {
    return this.get<SkillInfo[]>('/skills');
  }

  // ── Config / Providers ───────────────────────────────────────

  getConfig(): Promise<ConfigResponse> {
    return this.get<ConfigResponse>('/config');
  }

  reloadConfig(): Promise<ConfigResponse> {
    return this.post<ConfigResponse>('/config/reload');
  }

  listProviders(): Promise<ProvidersResponse> {
    return this.get<ProvidersResponse>('/providers');
  }

  createProvider(req: CreateProviderRequest): Promise<ProviderInfo> {
    return this.post<ProviderInfo>('/providers', req);
  }

  patchProvider(name: string, req: PatchProviderRequest): Promise<ProviderInfo> {
    return this.patch<ProviderInfo>(`/providers/${encodeURIComponent(name)}`, req);
  }

  deleteProvider(name: string): Promise<ProvidersResponse> {
    return this.delete<ProvidersResponse>(`/providers/${encodeURIComponent(name)}`);
  }

  setDefaultProvider(name: string): Promise<ConfigResponse> {
    return this.post<ConfigResponse>(`/providers/${encodeURIComponent(name)}/default`);
  }

  patchThinking(name: string, req: PatchThinkingRequest): Promise<ProviderInfo> {
    return this.patch<ProviderInfo>(`/providers/${encodeURIComponent(name)}/thinking`, req);
  }

  // ── Auth / CodingPlan ────────────────────────────────────────

  authStatus(): Promise<AuthStatusResponse> {
    return this.get<AuthStatusResponse>('/auth/status');
  }

  startLogin(openBrowser = true): Promise<LoginStartResponse> {
    return this.post<LoginStartResponse>('/auth/login/start', {
      open_browser: openBrowser,
    });
  }

  pollLogin(loginId: string): Promise<LoginPollResponse> {
    return this.post<LoginPollResponse>(`/auth/login/${encodeURIComponent(loginId)}/poll`);
  }

  cancelLogin(loginId: string): Promise<{ success: boolean }> {
    return this.delete<{ success: boolean }>(`/auth/login/${encodeURIComponent(loginId)}`);
  }

  logout(): Promise<AuthStatusResponse> {
    return this.post<AuthStatusResponse>('/auth/logout');
  }

  setupCodingPlan(loginId?: string): Promise<CodingPlanSetupResponse> {
    return this.post<CodingPlanSetupResponse>('/codingplan/setup', { login_id: loginId });
  }

  // ── Sessions ──────────────────────────────────────────────────

  listSessions(): Promise<SessionMeta[]> {
    return this.get<SessionMeta[]>('/sessions');
  }

  listProjectSessions(projectHash: string): Promise<SessionMeta[]> {
    return this.get<SessionMeta[]>(`/projects/${encodeURIComponent(projectHash)}/sessions`);
  }

  listSessionsForWorkingDir(workingDir: string): Promise<SessionMeta[]> {
    return this.get<SessionMeta[]>(`/sessions/by-working-dir?working_dir=${encodeURIComponent(workingDir)}`);
  }

  resolveSession(id: string): Promise<SessionMeta> {
    return this.get<SessionMeta>(`/sessions/resolve/${encodeURIComponent(id)}`);
  }

  getSession(projectHash: string, id: string): Promise<SessionDetail> {
    return this.get<SessionDetail>(`/projects/${projectHash}/sessions/${id}?include_reasoning=true`);
  }

  createSession(name?: string, workingDir?: string): Promise<CreateSessionResponse> {
    return this.post<CreateSessionResponse>('/sessions', {
      title: name,
      working_dir: workingDir,
    });
  }

  appendSessionMessages(
    sessionId: string,
    req: AppendSessionMessagesRequest,
  ): Promise<AppendSessionMessagesResponse> {
    return this.post<AppendSessionMessagesResponse>(
      `/sessions/${encodeURIComponent(sessionId)}/messages`,
      req,
    );
  }

  renameSession(projectHash: string, id: string, name: string): Promise<string> {
    return this.patch<string>(
      `/projects/${encodeURIComponent(projectHash)}/sessions/${encodeURIComponent(id)}/rename`,
      { name },
    );
  }

  deleteSession(projectHash: string, id: string): Promise<string> {
    return this.delete<string>(
      `/projects/${encodeURIComponent(projectHash)}/sessions/${encodeURIComponent(id)}`,
    );
  }

  searchSessions(query: string): Promise<SessionMeta[]> {
    return this.get<SessionMeta[]>(`/sessions/search?q=${encodeURIComponent(query)}`);
  }

  // ── Chat (SSE) ────────────────────────────────────────────────

  streamChat(req: ChatRequest, callbacks: ChatStreamCallbacks): AbortController {
    const controller = new AbortController();
    const payload = JSON.stringify(req);
    let terminalSeen = false;
    const guardedCallbacks: ChatStreamCallbacks = {
      ...callbacks,
      onDone: (...args) => {
        if (terminalSeen) return;
        terminalSeen = true;
        callbacks.onDone(...args);
      },
      onStopped: () => {
        if (terminalSeen) return;
        terminalSeen = true;
        callbacks.onStopped();
      },
      onError: (message) => {
        if (terminalSeen) return;
        terminalSeen = true;
        callbacks.onError(message);
      },
    };

    const token = readDaemonToken(this.port);
    const options: http.RequestOptions = {
      hostname: this.host,
      port: this.port,
      path: '/chat',
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'Accept': 'text/event-stream',
        'X-AtomCode-Client': 'vscode',
        ...(token ? { Authorization: `Bearer ${token}` } : {}),
        'Content-Length': Buffer.byteLength(payload),
      },
    };

    const httpReq = http.request(options, (res) => {
      if (!res.statusCode || res.statusCode >= 400) {
        const chunks: Buffer[] = [];
        res.on('data', (chunk: Buffer) => chunks.push(chunk));
        res.on('end', () => {
          const raw = Buffer.concat(chunks).toString('utf-8');
          guardedCallbacks.onError(`HTTP ${res.statusCode}: ${this.errorMessage(res.statusCode, raw)}`);
        });
        return;
      }

      let buffer = '';

      res.setEncoding('utf-8');
      res.on('data', (chunk: string) => {
        buffer += chunk;
        const lines = buffer.split('\n');
        // Keep the last potentially incomplete line in the buffer
        buffer = lines.pop() || '';

        for (const line of lines) {
          const trimmed = line.trim();

          // Skip empty lines and comments / keep-alive pings
          if (!trimmed || trimmed.startsWith(':')) {
            continue;
          }

          // SSE data line
          if (trimmed.startsWith('data: ')) {
            const data = trimmed.slice(6);
            if (!terminalSeen) {
              this.handleSSEData(data, guardedCallbacks);
            }
          }
        }
      });

      res.on('end', () => {
        // Process any remaining data in the buffer
        if (!terminalSeen && buffer.trim().startsWith('data: ')) {
          const data = buffer.trim().slice(6);
          this.handleSSEData(data, guardedCallbacks);
        }
        if (!terminalSeen) {
          if (controller.signal.aborted) {
            guardedCallbacks.onStopped();
          } else {
            guardedCallbacks.onError('Stream ended before a terminal event');
          }
        }
      });

      res.on('error', (err) => {
        const classified = classifyDaemonStreamError(err.message, controller.signal.aborted);
        if (classified.type === 'stopped') {
          guardedCallbacks.onStopped();
        } else {
          guardedCallbacks.onError(classified.message);
        }
      });
    });

    httpReq.on('error', (err: NodeJS.ErrnoException) => {
      if (err.code === 'ECONNREFUSED') {
        // Try auto-reconnect for streaming too
        if (this.onConnectionLost) {
          this.onConnectionLost().then((restarted) => {
            if (restarted) {
              // Retry the stream by calling streamChat again
              const retryController = this.streamChat(req, callbacks);
              // Forward abort from original controller to retry.
              // Check if already aborted (event already fired) to avoid missing the signal.
              if (controller.signal.aborted) {
                retryController.abort();
              } else {
                controller.signal.addEventListener('abort', () => retryController.abort());
              }
            } else {
              guardedCallbacks.onError('Daemon not running');
            }
          }).catch(() => {
            guardedCallbacks.onError('Daemon not running');
          });
        } else {
          guardedCallbacks.onError('Daemon not running');
        }
      } else if (controller.signal.aborted) {
        // Intentional abort, don't report as error
        guardedCallbacks.onStopped();
      } else {
        guardedCallbacks.onError(`Connection error: ${err.message}`);
      }
    });

    // Wire up abort
    controller.signal.addEventListener('abort', () => {
      httpReq.destroy();
    });

    httpReq.write(payload);
    httpReq.end();

    return controller;
  }

  private handleSSEData(data: string, callbacks: ChatStreamCallbacks): void {
    let event: ChatEvent;
    try {
      event = JSON.parse(data) as ChatEvent;
    } catch {
      // Skip malformed JSON, don't crash
      return;
    }

    switch (event.type) {
      case 'runtime_info':
        callbacks.onRuntimeInfo?.(event.provider, event.model);
        break;
      case 'mode':
        callbacks.onMode?.(event.mode);
        break;
      case 'text':
        callbacks.onText(event.content);
        break;
      case 'reasoning':
        callbacks.onReasoning?.(event.content);
        break;
      case 'internal_round':
        callbacks.onInternalRound?.(event.origin);
        break;
      case 'steered':
        callbacks.onSteered?.(event.client_input_id);
        break;
      case 'steer_withdrawn':
        callbacks.onSteerWithdrawn?.(event.client_input_id);
        break;
      case 'tool_batch':
        callbacks.onToolBatch(
          event.calls.map((c) => ({ id: c.id, name: c.name, args: c.arguments })),
        );
        break;
      case 'tool_start':
        callbacks.onToolStart(event.id, event.name, event.arguments);
        break;
      case 'tool_progress':
        callbacks.onToolProgress(event.id, event.progress);
        break;
      case 'tool_result':
        callbacks.onToolResult(event.id, event.name, event.output, event.success, event.duration_ms);
        break;
      case 'permission_request':
        callbacks.onPermissionRequest({
          sessionId: event.session_id,
          toolName: event.tool_name,
          reason: event.reason,
          callId: event.call_id,
          ...(event.approval_id ? { approvalId: event.approval_id } : {}),
          args: event.arguments,
          ...(event.once ? { once: true } : {}),
        });
        break;
      case 'user_input_request': {
        // The daemon flattens the question fields onto the event itself
        // (question/header/mode/options/questions at top level, no nested
        // payload); `questions` carries the multi-question batch form.
        const { session_id, request_id, ...payload } = event;
        callbacks.onUserInputRequest?.({
          sessionId: session_id,
          requestId: request_id,
          payload,
        });
        break;
      }
      case 'permission_resolved':
        callbacks.onPermissionResolved?.(event.call_id, event.approval_id);
        break;
      case 'user_input_resolved':
        callbacks.onUserInputResolved?.(event.request_id);
        break;
      case 'tokens':
        callbacks.onTokens(event.prompt, event.completion, event.total);
        break;
      case 'artifact_start':
        callbacks.onArtifactStart(event.id, event.artifact_type, event.language, event.title);
        break;
      case 'artifact_content':
        callbacks.onArtifactContent(event.id, event.content);
        break;
      case 'artifact_end':
        callbacks.onArtifactEnd(event.id);
        break;
      case 'warning':
        callbacks.onWarning(event.message);
        break;
      case 'persistence_warning':
        callbacks.onPersistenceWarning?.(event.message);
        break;
      case 'rate_limited':
        callbacks.onRateLimited({
          resetAtDisplay: event.reset_at_display,
          resetLabel: event.reset_label,
          secsUntilReset: event.secs_until_reset ?? undefined,
          autoResuming: event.auto_resuming,
          serverMessage: event.server_message ?? undefined,
        });
        break;
      case 'done':
        callbacks.onDone(
          event.tokens,
          event.tool_calls,
          event.session_id,
          event.stop_reason,
          event.message,
        );
        break;
      case 'stopped':
        callbacks.onStopped();
        break;
      case 'error':
        callbacks.onError(event.message);
        break;
    }
  }

  // ── Stop generation ───────────────────────────────────────────

  stopGeneration(sessionId: string): Promise<{ success: boolean; message: string }> {
    return this.post<{ success: boolean; message: string }>('/chat/stop', { session_id: sessionId });
  }

  activeSessions(): Promise<string[]> {
    return this.get<string[]>('/chat/active');
  }

  // ── CUE (inline completion) ────────────────────────────────────

  /**
   * Ask the daemon for the completion at the cursor.
   *
   * The daemon owns the credential and the model, so this carries code — never
   * a key. The editor can abort the POST as soon as its suggestion is stale.
   */
  requestCueCompletion(
    request: CueCompletionRequest,
    signal: AbortSignal,
  ): Promise<CueCompletionResponse> {
    return this.request<CueCompletionResponse>('POST', '/cue/complete', request, CUE_TRANSPORT_TIMEOUT, signal);
  }
}
