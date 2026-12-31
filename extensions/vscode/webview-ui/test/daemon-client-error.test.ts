import assert from 'node:assert/strict';
import * as http from 'node:http';
import { DaemonClient, REQUEST_BODY_TOO_LARGE_MESSAGE, classifyDaemonStreamError, formatDaemonHttpError, sessionInUseId } from '../../src/daemon/client';

function testSessionInUseIsRecognised() {
  // What a runtime says when the terminal (or the other IDE) holds the lease.
  const message = 'coding runtime prepare failed: session "0f1b59ae-b738-4e95-80fd-6c0525b1a660" is already in use by another runtime';
  assert.equal(sessionInUseId(message), '0f1b59ae-b738-4e95-80fd-6c0525b1a660');
  // The bare store error (no quoting) must match too.
  assert.equal(
    sessionInUseId('session s1 is already in use by another runtime'),
    's1',
  );
  assert.equal(sessionInUseId('准备运行环境失败：会话 s1 已被另一个运行环境使用'), 's1');
  assert.equal(sessionInUseId('没能启动会话：会话 s1 已在另一个窗口或编辑器中打开，请先在那边关闭它'), 's1');
  assert.equal(sessionInUseId('session s1 is already in use in another window or editor; close it there first'), 's1');
}

function testOrdinaryErrorsAreNotMistakenForLeaseConflicts() {
  assert.equal(sessionInUseId('stream closed before the response completed'), null);
  assert.equal(sessionInUseId('session "abc" failed to load'), null);
  assert.equal(sessionInUseId(''), null);
}

function testBodyLimitErrorIsReadable() {
  assert.equal(
    formatDaemonHttpError(413, 'Failed to buffer the request body: length limit exceeded'),
    REQUEST_BODY_TOO_LARGE_MESSAGE,
  );
}

function testJsonWrappedBodyLimitErrorIsReadable() {
  assert.equal(
    formatDaemonHttpError(413, JSON.stringify({ message: 'Failed to buffer the request body: length limit exceeded' })),
    REQUEST_BODY_TOO_LARGE_MESSAGE,
  );
}

function testRegularErrorsKeepServerMessage() {
  assert.equal(formatDaemonHttpError(500, JSON.stringify({ error: 'boom' })), 'boom');
}

function testManualAbortStreamErrorIsStopped() {
  assert.deepEqual(classifyDaemonStreamError('aborted', true), { type: 'stopped' });
}

function testNonManualAbortStreamErrorKeepsMessage() {
  assert.deepEqual(classifyDaemonStreamError('socket hang up', false), {
    type: 'error',
    message: 'Stream error: socket hang up',
  });
}

function testPermissionRequestSseIsForwardedToCallback() {
  const client = new DaemonClient(13456);
  let received: unknown;
  const callbacks = {
    onText: () => undefined,
    onToolBatch: () => undefined,
    onToolStart: () => undefined,
    onToolResult: () => undefined,
    onTokens: () => undefined,
    onArtifactStart: () => undefined,
    onArtifactContent: () => undefined,
    onArtifactEnd: () => undefined,
    onDone: () => undefined,
    onStopped: () => undefined,
    onError: () => undefined,
    onWarning: () => undefined,
    onRateLimited: () => undefined,
    onPermissionRequest: (request: unknown) => {
      received = request;
    },
  };

  (client as unknown as { handleSSEData: (data: string, callbacks: unknown) => void })
    .handleSSEData(JSON.stringify({
      type: 'permission_request',
      session_id: 'session-1',
      tool_name: 'write_file',
      reason: 'Modify workspace file',
      call_id: 'call-1',
      approval_id: 'approval-1',
      arguments: '{"path":"README.md"}',
      once: true,
    }), callbacks);

  assert.deepEqual(received, {
    sessionId: 'session-1',
    toolName: 'write_file',
    reason: 'Modify workspace file',
    callId: 'call-1',
    approvalId: 'approval-1',
    args: '{"path":"README.md"}',
    once: true,
  });
}

function testWarningSseIsForwardedToCallback() {
  const client = new DaemonClient(13456);
  let received: unknown;
  const callbacks = {
    onText: () => undefined,
    onToolBatch: () => undefined,
    onToolStart: () => undefined,
    onToolResult: () => undefined,
    onTokens: () => undefined,
    onArtifactStart: () => undefined,
    onArtifactContent: () => undefined,
    onArtifactEnd: () => undefined,
    onDone: () => undefined,
    onStopped: () => undefined,
    onError: () => undefined,
    onWarning: (message: string) => {
      received = message;
    },
    onRateLimited: () => undefined,
    onPermissionRequest: () => undefined,
  };

  (client as unknown as { handleSSEData: (data: string, callbacks: unknown) => void })
    .handleSSEData(JSON.stringify({
      type: 'warning',
      message: 'temporary degraded stream',
    }), callbacks);

  assert.equal(received, 'temporary degraded stream');
}

function testRateLimitedSseIsForwardedToCallback() {
  const client = new DaemonClient(13456);
  let received: unknown;
  const callbacks = {
    onText: () => undefined,
    onToolBatch: () => undefined,
    onToolStart: () => undefined,
    onToolResult: () => undefined,
    onTokens: () => undefined,
    onArtifactStart: () => undefined,
    onArtifactContent: () => undefined,
    onArtifactEnd: () => undefined,
    onDone: () => undefined,
    onStopped: () => undefined,
    onError: () => undefined,
    onWarning: () => undefined,
    onRateLimited: (event: unknown) => {
      received = event;
    },
    onPermissionRequest: () => undefined,
  };

  (client as unknown as { handleSSEData: (data: string, callbacks: unknown) => void })
    .handleSSEData(JSON.stringify({
      type: 'rate_limited',
      // Field for field what the daemon's `ChatEvent::RateLimited` serializes to.
      reset_at_display: '18:09',
      reset_label: '5h',
      secs_until_reset: 7200,
      auto_resuming: false,
      server_message: null,
    }), callbacks);

  assert.deepEqual(received, {
    resetAtDisplay: '18:09',
    resetLabel: '5h',
    secsUntilReset: 7200,
    autoResuming: false,
    serverMessage: undefined,
  });
}

function testDoneSseForwardsAuthoritativeStopReason() {
  const client = new DaemonClient(13456);
  let received: unknown;
  const callbacks = {
    onText: () => undefined,
    onToolBatch: () => undefined,
    onToolStart: () => undefined,
    onToolProgress: () => undefined,
    onToolResult: () => undefined,
    onTokens: () => undefined,
    onArtifactStart: () => undefined,
    onArtifactContent: () => undefined,
    onArtifactEnd: () => undefined,
    onDone: (...args: unknown[]) => { received = args; },
    onStopped: () => undefined,
    onError: () => undefined,
    onWarning: () => undefined,
    onRateLimited: () => undefined,
    onPermissionRequest: () => undefined,
  };

  (client as unknown as { handleSSEData: (data: string, callbacks: unknown) => void })
    .handleSSEData(JSON.stringify({
      type: 'done',
      tokens: 42,
      tool_calls: 4,
      session_id: 'session-1',
      stop_reason: 'tool_loop_detected',
      message: 'The turn stopped before another repeated call.',
    }), callbacks);

  assert.deepEqual(received, [
    42,
    4,
    'session-1',
    'tool_loop_detected',
    'The turn stopped before another repeated call.',
  ]);
}

async function testCleanEofWithoutTerminalFailsTheStream() {
  const server = http.createServer((_request, response) => {
    response.writeHead(200, { 'Content-Type': 'text/event-stream' });
    response.end('data: {"type":"text","content":"partial"}\n\n');
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));

  try {
    const address = server.address();
    assert.ok(address && typeof address !== 'string');
    const client = new DaemonClient(address.port);
    const errors: string[] = [];
    const terminal = new Promise<void>((resolve) => {
      client.streamChat({ message: 'hello' }, {
        onText: () => undefined,
        onToolBatch: () => undefined,
        onToolStart: () => undefined,
        onToolProgress: () => undefined,
        onToolResult: () => undefined,
        onTokens: () => undefined,
        onArtifactStart: () => undefined,
        onArtifactContent: () => undefined,
        onArtifactEnd: () => undefined,
        onDone: () => resolve(),
        onStopped: () => resolve(),
        onError: (message) => {
          errors.push(message);
          resolve();
        },
        onWarning: () => undefined,
        onRateLimited: () => undefined,
        onPermissionRequest: () => undefined,
      });
    });

    await Promise.race([
      terminal,
      new Promise((_, reject) => setTimeout(() => reject(new Error('stream EOF produced no terminal callback')), 1_000)),
    ]);
    assert.deepEqual(errors, ['Stream ended before a terminal event']);
  } finally {
    await new Promise<void>((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
  }
}

async function testCleanEofAfterDoneDoesNotEmitASecondTerminal() {
  const server = http.createServer((_request, response) => {
    response.writeHead(200, { 'Content-Type': 'text/event-stream' });
    response.end('data: {"type":"done","tokens":1,"tool_calls":0,"stop_reason":"stopped"}\n\n');
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));

  try {
    const address = server.address();
    assert.ok(address && typeof address !== 'string');
    const client = new DaemonClient(address.port);
    const terminals: string[] = [];
    client.streamChat({ message: 'hello' }, {
      onText: () => undefined,
      onToolBatch: () => undefined,
      onToolStart: () => undefined,
      onToolProgress: () => undefined,
      onToolResult: () => undefined,
      onTokens: () => undefined,
      onArtifactStart: () => undefined,
      onArtifactContent: () => undefined,
      onArtifactEnd: () => undefined,
      onDone: () => { terminals.push('done'); },
      onStopped: () => { terminals.push('stopped'); },
      onError: () => { terminals.push('error'); },
      onWarning: () => undefined,
      onRateLimited: () => undefined,
      onPermissionRequest: () => undefined,
    });

    await new Promise((resolve) => setTimeout(resolve, 100));
    assert.deepEqual(terminals, ['done']);
  } finally {
    await new Promise<void>((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
  }
}

async function testEventsAfterTerminalAreIgnored() {
  const server = http.createServer((_request, response) => {
    response.writeHead(200, { 'Content-Type': 'text/event-stream' });
    response.end([
      'data: {"type":"done","tokens":1,"tool_calls":0,"stop_reason":"stopped"}',
      'data: {"type":"text","content":"late text"}',
      '',
    ].join('\n'));
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));

  try {
    const address = server.address();
    assert.ok(address && typeof address !== 'string');
    const client = new DaemonClient(address.port);
    const terminals: string[] = [];
    const text: string[] = [];
    client.streamChat({ message: 'hello' }, {
      onText: (content) => { text.push(content); },
      onToolBatch: () => undefined,
      onToolStart: () => undefined,
      onToolProgress: () => undefined,
      onToolResult: () => undefined,
      onTokens: () => undefined,
      onArtifactStart: () => undefined,
      onArtifactContent: () => undefined,
      onArtifactEnd: () => undefined,
      onDone: () => { terminals.push('done'); },
      onStopped: () => { terminals.push('stopped'); },
      onError: () => { terminals.push('error'); },
      onWarning: () => undefined,
      onRateLimited: () => undefined,
      onPermissionRequest: () => undefined,
    });

    await new Promise((resolve) => setTimeout(resolve, 100));
    assert.deepEqual(terminals, ['done']);
    assert.deepEqual(text, []);
  } finally {
    await new Promise<void>((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
  }
}

testBodyLimitErrorIsReadable();
testJsonWrappedBodyLimitErrorIsReadable();
testRegularErrorsKeepServerMessage();
testSessionInUseIsRecognised();
testOrdinaryErrorsAreNotMistakenForLeaseConflicts();
testManualAbortStreamErrorIsStopped();
testNonManualAbortStreamErrorKeepsMessage();
testPermissionRequestSseIsForwardedToCallback();
testWarningSseIsForwardedToCallback();
testRateLimitedSseIsForwardedToCallback();
testDoneSseForwardsAuthoritativeStopReason();
async function testPermissionAnswerEchoesBothIdentitiesOverHttp() {
  let body = '';
  const server = http.createServer((req, res) => {
    req.on('data', chunk => { body += chunk.toString(); });
    req.on('end', () => { res.setHeader('Content-Type', 'application/json'); res.end('{"success":true}'); });
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    const port = (server.address() as { port: number }).port;
    const result = await new DaemonClient(port).sendPermissionDecision('session', 'allow', 'mcp__browser-use__browser_click', 'call', 'approval');
    assert.equal(result.success, true);
    assert.deepEqual(JSON.parse(body), {session_id:'session',decision:'allow',tool_name:'mcp__browser-use__browser_click',call_id:'call',approval_id:'approval'});
  } finally {
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
}

void Promise.resolve()
  .then(testPermissionAnswerEchoesBothIdentitiesOverHttp)
  .then(testCleanEofWithoutTerminalFailsTheStream)
  .then(testCleanEofAfterDoneDoesNotEmitASecondTerminal)
  .then(testEventsAfterTerminalAreIgnored)
  .catch((error) => {
    console.error(error);
    process.exit(1);
  });
