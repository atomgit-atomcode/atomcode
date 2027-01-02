export type ApprovalMode = 'build' | 'plan' | 'bypass' | 'accept_edits';

// Chat
export interface ChatRequest {
  message: string;
  working_dir?: string;
  provider?: string;
  session_id?: string;
  images?: ImageInput[];
  approval_mode?: ApprovalMode;
  /** Capability declaration: this client implements `/chat/user-input`. */
  interactive_user_input?: boolean;
}

export interface ImageInput {
  media_type: string;
  data: string;
  missing?: boolean;
}

export type ChatStopReason =
  | 'stopped'
  | 'max_rounds'
  | 'max_continuations'
  | 'repeat_loop'
  | 'tool_loop_detected'
  | 'provider_error'
  | 'timeout'
  | 'cancelled'
  | 'prompt_rejected'
  | 'rate_limited';

export interface SkillInfo {
  name: string;
  description: string;
}

export interface ApprovalModeResponse {
  ok: boolean;
  mode: ApprovalMode;
  /** Running sessions that keep their previous mode until the next message. */
  running_unchanged?: string[];
}

export type ChatEvent =
  | { type: 'runtime_info'; provider: string; model: string }
  | { type: 'mode'; mode: ApprovalMode }
  | { type: 'text'; content: string }
  | { type: 'reasoning'; content: string }
  | { type: 'internal_round'; origin: string }
  | { type: 'steered'; client_input_id: string }
  | { type: 'steer_withdrawn'; client_input_id: string }
  | { type: 'tool_batch'; calls: Array<{ id: string; name: string; arguments: string }> }
  | { type: 'tool_start'; id?: string; name: string; arguments: string }
  | { type: 'tool_progress'; id: string; progress: string }
  | { type: 'tool_result'; id?: string; name: string; output: string; success: boolean; duration_ms: number }
  | { type: 'tokens'; prompt: number; completion: number; total: number }
  | { type: 'artifact_start'; id: string; artifact_type: string; language?: string; title?: string }
  | { type: 'artifact_content'; id: string; content: string }
  | { type: 'artifact_end'; id: string }
  | { type: 'permission_request'; session_id: string; approval_id?: string; tool_name: string; reason: string; call_id: string; arguments: string; once?: boolean }
  | ({ type: 'user_input_request'; session_id: string; request_id: number } & UserInputPayload)
  | { type: 'permission_resolved'; call_id: string; approval_id: string }
  | { type: 'user_input_resolved'; request_id: number }
  | { type: 'warning'; message: string }
  | { type: 'persistence_warning'; message: string }
  | { type: 'rate_limited'; reset_at_display: string; reset_label: string; secs_until_reset?: number | null; auto_resuming: boolean; server_message?: string | null }
  | { type: 'done'; tokens: number; tool_calls: number; session_id?: string; stop_reason?: ChatStopReason; message?: string }
  | { type: 'stopped' }
  | { type: 'error'; message: string };

/** `rate_limited` as the webview receives it. Mirrored in webview-ui/src/state/types.ts. */
export interface RateLimitNotice {
  /** Wall-clock reset time; empty when the provider gave none. */
  resetAtDisplay: string;
  /** Server-written description of the quota window; empty when the 429 is not a plan quota. */
  resetLabel: string;
  secsUntilReset?: number;
  /** true: the kernel waits and retries by itself. false: the turn has stopped. */
  autoResuming: boolean;
  serverMessage?: string;
}

export type PermissionDecision = 'allow' | 'deny' | 'always_allow' | 'allow_persist';

/** Mirrors the `request_user_input` tool arguments, flattened into the event payload. */
export interface UserInputPayload {
  header?: string;
  question?: string;
  mode?: 'single' | 'multiple' | 'text';
  options?: Array<{ label: string; description?: string }>;
  questions?: UserInputPayload[];
  question_call_id?: string;
  /** Legacy switch; the daemon normalizes it to true so free text stays available. */
  custom?: boolean;
}

export interface SteerRequest {
  session_id: string;
  message: string;
  images?: ImageInput[];
  /** Names the message in the turn's `steered` / `steer_withdrawn` events. */
  client_input_id: string;
}

export interface SteerResponse {
  accepted: boolean;
  /** `not_running`: there is no turn to send it into. */
  reason?: string;
  error?: string;
}

export interface UserInputAnswerResponse {
  accepted: boolean;
  error?: string;
}

export interface PermissionDecisionResponse {
  success: boolean;
  error?: string;
}

// Health
export interface HealthResponse {
  status: string;
  version: string;
  service: string;
  binary_hash?: string;
  instance_id?: string;
}

// Project
export interface ProjectState {
  working_dir: string;
  previous_dir?: string;
  recent_dirs: string[];
  name: string;
  project_hash: string;
}

export interface ChangeDirResponse {
  success: boolean;
  message: string;
  current_dir: string;
  project_hash: string;
}

// Models
export interface ModelInfo {
  provider: string;
  model: string;
  provider_type: string;
  is_default: boolean;
  effort_applicable?: boolean;
  /** Levels this endpoint exposes (`low|medium|high|xhigh|max`), from the daemon. */
  effort_levels?: string[];
  reasoning_effort?: string | null;
  has_api_key?: boolean;
  base_url?: string;
  thinking_enabled?: boolean;
  thinking_budget?: number;
}

// Auth / config / providers
export interface UserInfo {
  id: string;
  username: string;
  name?: string;
  email?: string;
  avatar_url?: string;
}

export interface AuthStatusResponse {
  logged_in: boolean;
  expired: boolean;
  auth_path: string;
  user: UserInfo | null;
  token: {
    token_type: string;
    expires_in?: number;
    created_at: number;
    has_refresh_token: boolean;
  } | null;
}

export interface LoginStartResponse {
  login_id: string;
  url: string;
  expires_in_seconds: number;
  daemon_instance_id?: string;
}

export interface LoginPollResponse {
  status: 'pending' | 'authorized' | 'expired' | 'cancelled' | 'failed';
  user: UserInfo | null;
  code?: string;
  message?: string;
  retry_after_ms?: number;
}

export interface ProviderInfo {
  name: string;
  type: string;
  model: string;
  base_url?: string;
  has_api_key: boolean;
  requires_login?: boolean;
  is_default: boolean;
  context_window: number;
  max_tokens?: number;
  thinking_enabled?: boolean;
  thinking_budget?: number;
  thinking_type?: string;
  thinking_keep?: string;
  reasoning_history?: string;
  reasoning_effort?: string | null;
  skip_tls_verify: boolean;
  ephemeral: boolean;
}

export interface ConfigResponse {
  path: string;
  default_provider: string;
  default_workdir?: string;
  providers: ProviderInfo[];
}

export interface ProvidersResponse {
  default_provider: string;
  providers: ProviderInfo[];
}

export interface CreateProviderRequest {
  name: string;
  type: string;
  model: string;
  api_key?: string;
  base_url?: string;
  user_agent?: string;
  context_window?: number;
  max_tokens?: number;
  thinking_type?: string;
  thinking_keep?: string;
  reasoning_history?: string;
  thinking_enabled?: boolean;
  thinking_budget?: number;
  skip_tls_verify?: boolean;
  set_default?: boolean;
}

export interface PatchProviderRequest {
  type?: string;
  model?: string;
  api_key?: string | null;
  clear_api_key?: boolean;
  base_url?: string | null;
  clear_base_url?: boolean;
  user_agent?: string | null;
  clear_user_agent?: boolean;
  context_window?: number;
  max_tokens?: number | null;
  clear_max_tokens?: boolean;
  thinking_enabled?: boolean | null;
  thinking_budget?: number | null;
  thinking_type?: string | null;
  thinking_keep?: string | null;
  reasoning_history?: string | null;
  skip_tls_verify?: boolean;
}

export interface PatchThinkingRequest {
  enabled?: boolean;
  budget?: number;
  type?: string | null;
  keep?: string | null;
  reasoning_history?: string | null;
}

export interface CodingPlanSetupResponse {
  success: boolean;
  report_text: string;
  default_provider: string;
  providers: ProviderInfo[];
  steps: {
    login: { status: string; message: string };
    claim: { status: string; message: string };
    models: { status: string; message: string };
    status: { status: string; message: string };
  };
}

// Sessions
export interface SessionMeta {
  id: string;
  name: string;
  working_dir?: string;
  project_hash?: string;
  created_at: number;
  updated_at: number;
  message_count: number;
  file_size: number;
}

export interface SessionDetail {
  id: string;
  name: string;
  working_dir: string;
  created_at: number;
  updated_at: number;
  message_count: number;
  messages: MessageInfo[];
  /** Persisted todo list (sidecar). Empty when absent/stale — derive from messages. */
  todos?: Array<{ content: string; status: string }>;
}

export interface MessageInfo {
  reasoning?: string;
  role: string;
  content: string;
  synthetic?: boolean;
  internal_origin?: string;
  internalOrigin?: string;
  images?: ImageInput[];
  tool_calls?: ToolCallInfo[];
  tool_result?: ToolResultInfo;
  artifacts?: ArtifactInfo[];
}

export interface ToolCallInfo {
  id: string;
  name: string;
  arguments: string;
  display: string;
}

export interface ToolResultInfo {
  call_id?: string;
  success: boolean;
  summary: string;
  line_count: number;
}

export interface ArtifactInfo {
  id: string;
  artifact_type: string;
  title?: string;
  language?: string;
  content: string;
}

export interface CreateSessionResponse {
  id: string;
  name: string;
  working_dir: string;
  project_hash: string;
  created_at: number;
}

export interface AppendSessionMessage {
  role: 'user' | 'assistant';
  content: string;
}

export interface AppendSessionMessagesRequest {
  working_dir?: string;
  messages: AppendSessionMessage[];
}

export interface AppendSessionMessagesResponse {
  success: boolean;
  session_id: string;
  message_count: number;
  project_hash: string;
}

// Callbacks for SSE streaming
export interface ChatStreamCallbacks {
  onRuntimeInfo?: (provider: string, model: string) => void;
  onMode?: (mode: ApprovalMode) => void;
  onText: (content: string) => void;
  onUserInputRequest?: (request: { sessionId: string; requestId: number; payload: UserInputPayload }) => void;
  /** The request is settled: answered here, withdrawn, or let through by Auto. */
  onPermissionResolved?: (callId: string, approvalId: string) => void;
  onUserInputResolved?: (requestId: number) => void;
  onReasoning?: (content: string) => void;
  /** The model has a message sent with `steer`: it stands at this point of the turn. */
  onSteered?: (clientInputId: string) => void;
  /** A message sent with `steer` never reached the model. */
  onSteerWithdrawn?: (clientInputId: string) => void;
  onInternalRound?: (origin: string) => void;
  onToolBatch: (calls: Array<{ id: string; name: string; args: string }>) => void;
  onToolStart: (id: string | undefined, name: string, args: string) => void;
  onToolProgress: (id: string, progress: string) => void;
  onToolResult: (id: string | undefined, name: string, output: string, success: boolean, durationMs: number) => void;
  onPermissionRequest: (request: { sessionId: string; toolName: string; reason: string; callId: string; approvalId?: string; args: string; once?: boolean }) => void;
  onTokens: (prompt: number, completion: number, total: number) => void;
  onArtifactStart: (id: string, type: string, language?: string, title?: string) => void;
  onArtifactContent: (id: string, content: string) => void;
  onArtifactEnd: (id: string) => void;
  onWarning: (message: string) => void;
  onPersistenceWarning?: (message: string) => void;
  onRateLimited: (event: RateLimitNotice) => void;
  onDone: (tokens: number, toolCalls: number, sessionId?: string, stopReason?: ChatStopReason, message?: string) => void;
  onStopped: () => void;
  onError: (message: string) => void;
}

// CUE — AI inline completion
export interface CueCompletionRequest {
  file_path: string;
  language_id: string;
  prefix: string;
  suffix: string;
  provider?: string;
}

export interface CueCompletionResponse {
  /** The text to insert at the cursor, or null when there is no suggestion. */
  completion: string | null;
  /** The model that answered. */
  model: string;
}
