import { test } from 'node:test';
import assert from 'node:assert/strict';

Object.defineProperty(globalThis, 'location', {
  value: new URL('http://localhost/?token=test-token'),
  configurable: true,
});

test('openWorkspaceFile scopes the host opener to the owning session', async () => {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    return new Response('{"success":true}', { status: 200 });
  }) as typeof fetch;

  try {
    const { openWorkspaceFile } = await import('./api.ts');
    await openWorkspaceFile('reports/result.md', 'session-1');
    assert.equal(calls[0].url, '/fs/open');
    assert.deepEqual(JSON.parse(String(calls[0].init?.body)), {
      path: 'reports/result.md',
      session_id: 'session-1',
    });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('searchFiles URL-encodes the dir and the raw @ token, returns matches', async () => {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    return new Response(
      JSON.stringify({
        path: '/work/erp',
        matches: [
          { path: 'src/main/java/ApplyStockController.java', is_dir: false },
          { path: 'src/apply/', is_dir: true },
        ],
      }),
      { status: 200 },
    );
  }) as typeof fetch;

  try {
    const { searchFiles } = await import('./api.ts');
    const r = await searchFiles('/work/erp', 'src/apply stock');
    // dir → path param; the raw token (incl. the space) → q param, both encoded.
    assert.equal(
      calls[0].url,
      '/fs/search?path=%2Fwork%2Ferp&q=src%2Fapply%20stock',
    );
    assert.equal(r.matches.length, 2);
    assert.deepEqual(r.matches[1], { path: 'src/apply/', is_dir: true });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('a saved account edit echoes the original connection and never retries stale credentials', async () => {
  const original = globalThis.fetch;
  const calls: unknown[] = [];
  globalThis.fetch = async (url, init) => {
    calls.push([String(url), init?.method, JSON.parse(String(init?.body))]);
    return Response.json({ code: 'connection_changed' }, { status: 409 });
  };
  try {
    const { editAccount } = await import('./api.ts');
    const expected = { provider: 'vendor-a', base_url: 'https://a.example/v1', has_api_key: true };
    const change = { base_url: 'https://b.example/v1', headers: { authorization: null } };
    await assert.rejects(editAccount({ id: 'saved', ...expected }, change), { status: 409, code: 'connection_changed' });
    assert.deepEqual(calls, [['/provider-accounts/saved', 'PATCH', { ...change, expected_connection: expected }]]);
  } finally { globalThis.fetch = original; }
});

test('gitDiff encodes the path and requested area', async () => {
  const calls: string[] = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL) => {
    calls.push(String(url));
    return new Response(JSON.stringify({
      path: 'src/a b.txt',
      kind: 'worktree',
      patch: '@@ -1 +1 @@',
      binary: false,
      truncated: false,
    }), { status: 200, headers: { 'Content-Type': 'application/json' } });
  }) as typeof fetch;

  try {
    const { gitDiff } = await import('./api.ts');
    const result = await gitDiff('src/a b.txt', 'worktree', { session_id: 'session/1', expected_root: '/a & b' });
    assert.equal(calls[0], '/git/diff?path=src%2Fa%20b.txt&kind=worktree&expected_root=%2Fa%20%26%20b&session_id=session%2F1');
    assert.equal(result.patch, '@@ -1 +1 @@');
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('Git actions echo the displayed target and never retry against the current project', async () => {
  const original = globalThis.fetch;
  const calls: Array<[string, unknown]> = [];
  globalThis.fetch = async (url, init) => {
    calls.push([String(url), init?.body ? JSON.parse(String(init.body)) : null]);
    if (url === '/git/push') return Response.json({ code: 'git_target_changed' }, { status: 409 });
    return Response.json({ output: '' });
  };
  try {
    const git = await import('./api.ts');
    const repo = { session_id: 'session/A&B', expected_root: '/work/A' };
    const directory = { expected_working_dir: '/new project' };
    await git.gitStatus(repo.session_id);
    await git.gitStatus();
    await git.gitStage(['a.txt'], repo);
    await git.gitUnstage(['a.txt'], repo);
    await git.gitCommit('First', repo);
    await git.gitPull(repo, 'origin', 'main');
    await git.gitInit(directory);
    await git.gitClone('example.git', 'copy', directory);
    await assert.rejects(git.gitPush(repo), { status: 409, code: 'git_target_changed' });
    assert.deepEqual(calls, [
      ['/git/status?session_id=session%2FA%26B', null],
      ['/git/status', null],
      ['/git/stage', { paths: ['a.txt'], ...repo }],
      ['/git/unstage', { paths: ['a.txt'], ...repo }],
      ['/git/commit', { message: 'First', ...repo }],
      ['/git/pull', { remote: 'origin', branch: 'main', ...repo }],
      ['/git/init', directory],
      ['/git/clone', { url: 'example.git', dir: 'copy', ...directory }],
      ['/git/push', repo],
    ]);
  } finally { globalThis.fetch = original; }
});

test('a refused live stop keeps its session scope and does not retry', async () => {
  const requests: unknown[] = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    requests.push([String(url), JSON.parse(String(init?.body))]);
    return Response.json({ accepted: false });
  };
  try {
    const { postLiveStop } = await import('./api.ts');
    await assert.rejects(postLiveStop('session/A&B'), /没有可以停止的回复/);
    assert.deepEqual(requests, [['/live/stop', {session_id:'session/A&B'}]]);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('a stop bound to a turn never falls back to the current turn', async () => {
  const requests: Array<[string, unknown]> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    requests.push([String(url),JSON.parse(String(init?.body))]);
    return Response.json({accepted:false});
  };
  try {
    const {postLiveStop} = await import('./api.ts');
    await assert.rejects(postLiveStop('s',{binding_id:'process:3',generation:1,turn_id:9}), /没有可以停止的回复/);
    assert.deepEqual(requests,[['/live/stop-turn',{session_id:'s',binding_id:'process:3',generation:1,turn_id:9}]]);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('postLiveMessage does not send approval_mode because live mode is global', async () => {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    return new Response(
      '{"accepted":true,"disposition":"steered","generation":3,"turn_id":7,"binding_id":"process:9"}',
      { status: 200 },
    );
  }) as typeof fetch;

  try {
    const { postLiveMessage } = await import('./api.ts');

    const receipt = await postLiveMessage('hello', undefined, undefined, 'session-1', 'input-1');

    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, '/live/message');
    const body = JSON.parse(String(calls[0].init?.body));
    assert.deepEqual(body, {
      message: 'hello',
      session_id: 'session-1',
      client_input_id: 'input-1',
    });
    assert.deepEqual(receipt, { disposition: 'steered', generation: 3, turn_id: 7, binding_id: 'process:9' });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('chat sends image bodies over 2 MiB and rejects bodies over 32 MiB before fetch', async () => {
  const requests: Array<{ url: string; bytes: number }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    requests.push({ url: String(url), bytes: new Blob([String(init?.body)]).size });
    return new Response(
      String(url) === '/live/message' ? '{"accepted":true}' : 'data: {"type":"done"}\n\n',
    );
  }) as typeof fetch;
  try {
    const { ApiCallError, postLiveMessage, streamChat } = await import('./api.ts');
    const send = (data: string) => {
      const message = '图片';
      const images = [{ media_type: 'image/png', data }];
      return [postLiveMessage(message, images), streamChat({ message, images }, () => {})];
    };
    await Promise.all(send('A'.repeat(2_365_524)));
    assert.deepEqual(requests.map(({ url }) => url), ['/live/message', '/chat']);
    assert.ok(requests.every(({ bytes }) => bytes > 2 * 1024 * 1024));
    await Promise.all(send('A'.repeat(32 * 1024 * 1024)).map(request => assert.rejects(
      request, error => error instanceof ApiCallError && error.status === 413,
    )));
    assert.equal(requests.length, 2);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('postLiveMessage accepts the legacy accepted-only receipt without retrying', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () => new Response('{"accepted":true}', { status: 200 })) as typeof fetch;
  try {
    const { postLiveMessage } = await import('./api.ts');
    assert.deepEqual(await postLiveMessage('hello'), {
      disposition: 'started',
      generation: 0,
      turn_id: 0,
    });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('postLiveMessage exposes the provider actually used for a busy-turn steer', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () => new Response(JSON.stringify({
    accepted: true,
    disposition: 'steered',
    generation: 4,
    turn_id: 9,
    provider: 'provider-active',
    provider_change_applied: false,
  }), { status: 200 })) as typeof fetch;
  try {
    const { postLiveMessage } = await import('./api.ts');
    assert.deepEqual(await postLiveMessage('continue', undefined, 'provider-requested'), {
      disposition: 'steered',
      generation: 4,
      turn_id: 9,
      provider: 'provider-active',
      providerChangeApplied: false,
    });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('postLiveProvider scopes the runtime switch to the active session', async () => {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    return new Response('{"ok":true}', { status: 200 });
  }) as typeof fetch;

  try {
    const { postLiveProvider } = await import('./api.ts');

    await postLiveProvider('provider-b', 'session-1');

    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, '/live/provider');
    assert.deepEqual(JSON.parse(String(calls[0].init?.body)), {
      provider: 'provider-b',
      session_id: 'session-1',
      persist: true,
    });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('live session switch returns a structured active-turn rejection', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () => new Response(
    JSON.stringify({ ok: false, active_turn: true, error: 'runtime is busy' }),
    { status: 200, headers: { 'Content-Type': 'application/json' } },
  )) as typeof fetch;

  try {
    const { postLiveSwitchSession } = await import('./api.ts');
    assert.deepEqual(await postLiveSwitchSession('session-2'), {
      ok: false,
      activeTurn: true,
      error: 'runtime is busy',
    });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('legacy embedded busy strings retain an actionable session-switch refusal', async () => {
  const originalFetch = globalThis.fetch;
  try {
    const { postLiveSwitchSession } = await import('./api.ts');
    for (const [message, expected] of [
      ['session switch rejected: RuntimeRejected("Failed { message: \"coding runtime is busy\" }")', true],
      ['session switch rejected: RuntimeRejected("session not found")', false],
    ] as const) {
      globalThis.fetch = (async () => new Response(JSON.stringify({ok:false,error:message}), {headers:{'Content-Type':'application/json'}})) as typeof fetch;
      assert.equal((await postLiveSwitchSession('other')).activeTurn, expected);
    }
  } finally { globalThis.fetch = originalFetch; }
});

test('live mode still rejects protocol-level failures', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () => new Response(
    JSON.stringify({ ok: false, error: 'runtime is busy' }),
    { status: 200, headers: { 'Content-Type': 'application/json' } },
  )) as typeof fetch;

  try {
    const { postLiveMode } = await import('./api.ts');
    await assert.rejects(
      () => postLiveMode('plan'),
      /runtime is busy/,
    );
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('postLiveUserInput rejects an answer the runtime did not accept', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () => new Response(
    JSON.stringify({ accepted: false }),
    { status: 200, headers: { 'Content-Type': 'application/json' } },
  )) as typeof fetch;

  try {
    const { postLiveUserInput } = await import('./api.ts');
    await assert.rejects(
      () => postLiveUserInput({
        request_id: 42,
        declined: false,
        selected: ['继续'],
        text: null,
      }),
      /did not accept/i,
    );
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('postLivePolicyInterventionResolution correlates the typed recovery action', async () => {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    return new Response('{"accepted":true}', { status: 200 });
  }) as typeof fetch;

  try {
    const { postLivePolicyInterventionResolution } = await import('./api.ts');
    await postLivePolicyInterventionResolution(42, 'skip_step');
    assert.equal(calls[0].url, '/live/policy-intervention');
    assert.deepEqual(JSON.parse(String(calls[0].init?.body)), {
      intervention_id: 42,
      action: 'skip_step',
    });
    // The conversation that raised it, when the page knows which one that is.
    await postLivePolicyInterventionResolution(7, 'end_task', 'session-b');
    assert.deepEqual(JSON.parse(String(calls[1].init?.body)), {
      intervention_id: 7,
      action: 'end_task',
      session_id: 'session-b',
    });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('postModeSelection names the session whose mode it is', async () => {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    return new Response('{"ok":true,"mode":"plan"}', { status: 200 });
  }) as typeof fetch;

  try {
    const { postModeSelection } = await import('./api.ts');
    const result = await postModeSelection('plan', { session_id: 'session-b' });
    assert.equal(result.mode, 'plan');
    assert.equal(calls[0].url, '/approval_mode');
    assert.deepEqual(JSON.parse(String(calls[0].init?.body)), { mode: 'plan', session_id: 'session-b', persist: true });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('postChatUserInput correlates the answer by session and native request id', async () => {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    return new Response('{"accepted":true}', { status: 200 });
  }) as typeof fetch;

  try {
    const { postChatUserInput } = await import('./api.ts');
    await postChatUserInput('session-1', {
      request_id: 42,
      declined: false,
      selected: ['继续'],
      text: null,
    });

    assert.equal(calls[0].url, '/chat/user-input');
    assert.deepEqual(JSON.parse(String(calls[0].init?.body)), {
      session_id: 'session-1',
      request_id: 42,
      declined: false,
      selected: ['继续'],
      text: null,
    });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('scoped live user input answers stay on the live endpoint even with a session id', async () => {
  const calls: string[] = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL) => {
    calls.push(String(url));
    return new Response('{"accepted":true}', { status: 200 });
  }) as typeof fetch;

  try {
    const { postUserInputAnswer } = await import('./api.ts');
    await postUserInputAnswer({
      type: 'user_input_request',
      request_id: 42,
      session_id: 'session-live',
      response_transport: 'live',
      header: 'Confirm',
      question: 'Continue?',
      mode: 'text',
      options: [],
    }, {
      request_id: 42,
      declined: true,
      selected: [],
      text: null,
    });

    assert.deepEqual(calls, ['/live/user-input']);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('chat user input answers use the session-correlated chat endpoint', async () => {
  const calls: string[] = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL) => {
    calls.push(String(url));
    return new Response('{"accepted":true}', { status: 200 });
  }) as typeof fetch;

  try {
    const { postUserInputAnswer } = await import('./api.ts');
    await postUserInputAnswer({
      type: 'user_input_request',
      request_id: 43,
      session_id: 'session-chat',
      response_transport: 'chat',
      header: 'Confirm',
      question: 'Continue?',
      mode: 'text',
      options: [],
    }, {
      request_id: 43,
      declined: false,
      selected: [],
      text: 'continue',
    });

    assert.deepEqual(calls, ['/chat/user-input']);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('chat user input without a session id fails closed before fetch', async () => {
  let fetchCalled = false;
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () => {
    fetchCalled = true;
    return new Response('{"accepted":true}', { status: 200 });
  }) as typeof fetch;

  try {
    const { postUserInputAnswer } = await import('./api.ts');
    await assert.rejects(
      () => postUserInputAnswer({
        type: 'user_input_request',
        request_id: 44,
        response_transport: 'chat',
        header: 'Confirm',
        question: 'Continue?',
        mode: 'text',
        options: [],
      }, {
        request_id: 44,
        declined: true,
        selected: [],
        text: null,
      }),
      /missing session_id/,
    );
    assert.equal(fetchCalled, false);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('a one-question questions payload still uses the batch response protocol', async () => {
  const { isUserInputBatch } = await import('./api.ts');
  assert.equal(isUserInputBatch({
    type: 'user_input_request',
    request_id: 42,
    header: '',
    question: '',
    mode: 'single',
    options: [],
    questions: [{
      header: 'Pick',
      question: 'Red or blue?',
      mode: 'single',
      options: [{ label: 'Red' }, { label: 'Blue' }],
    }],
  }), true);
});

test('collection APIs reject server error payloads instead of returning non-arrays', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () => new Response(
    JSON.stringify('session metadata is missing'),
    { status: 500, headers: { 'Content-Type': 'application/json' } },
  )) as typeof fetch;

  try {
    const { getModels, getProjects } = await import('./api.ts');
    await assert.rejects(() => getModels(), /session metadata is missing/);
    await assert.rejects(() => getProjects(), /session metadata is missing/);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('deleteSession surfaces the daemon conflict reason', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () => new Response(
    JSON.stringify({
      success: false,
      error: 'This session is active. Switch to or create another session, then try again.',
      code: 'SESSION_IN_USE',
      retryable: false,
    }),
    { status: 409, headers: { 'Content-Type': 'application/json' } },
  )) as typeof fetch;

  try {
    const { deleteSession, DeleteSessionError } = await import('./api.ts');
    const error = await deleteSession('0123456789abcdef', 's1').catch((cause) => cause);
    assert.ok(error instanceof DeleteSessionError);
    assert.equal(error.code, 'SESSION_IN_USE');
    assert.match(error.message, /session is active/i);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('streamChat rejects a clean EOF without an authoritative terminal', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () => new Response(
    'data: {"type":"text","content":"partial"}\n\n',
    { status: 200, headers: { 'Content-Type': 'text/event-stream' } },
  )) as typeof fetch;

  try {
    const { streamChat } = await import('./api.ts');
    const events: unknown[] = [];
    await assert.rejects(
      () => streamChat({ message: 'hello' }, (event) => events.push(event)),
      { name: 'ApiStreamInterruptedError' },
    );
    assert.deepEqual(events, [{ type: 'text', content: 'partial' }]);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('streamChat counts SSE keepalives and rejects a silently stalled response', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const originalFetch = globalThis.fetch;
  const { streamChat } = await import('./api.ts');
  const { readable, writable } = new TransformStream<Uint8Array>();
  const writer = writable.getWriter();
  let streamSignal: AbortSignal | undefined;
  globalThis.fetch = async (_url, init) => {
    streamSignal = init?.signal ?? undefined;
    streamSignal?.addEventListener('abort', () => { void writer.abort(streamSignal?.reason); }, { once: true });
    return new Response(readable);
  };

  try {
    const events: unknown[] = [];
    const pending = streamChat({ message: 'hello' }, event => events.push(event));
    const failure = assert.rejects(pending, { name: 'ApiStreamInterruptedError' });
    const encoder = new TextEncoder();
    await writer.write(encoder.encode('data: {"type":"text","content":"partial"}\n\n'));
    t.mock.timers.tick(30000);
    await writer.write(encoder.encode(': ping\n\n'));
    t.mock.timers.tick(44999);
    assert.equal(streamSignal?.aborted, false);
    t.mock.timers.tick(1);
    await failure;
    assert.deepEqual(events, [{ type: 'text', content: 'partial' }]);
    assert.equal(readable.locked, false);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('streamChat accepts done, stopped, and error as authoritative terminals', async () => {
  const originalFetch = globalThis.fetch;
  const { streamChat } = await import('./api.ts');

  try {
    for (const terminal of [
      { type: 'done', tokens: null, tool_calls: null, session_id: 'session-1' },
      { type: 'stopped' },
      { type: 'error', message: 'provider failed' },
    ]) {
      globalThis.fetch = (async () => new Response(
        `data: ${JSON.stringify(terminal)}\n\n`,
        { status: 200, headers: { 'Content-Type': 'text/event-stream' } },
      )) as typeof fetch;
      await streamChat({ message: 'hello' }, () => {});
    }
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('streamChat preserves partial output and identifies a disconnected response body', async () => {
  const originalFetch = globalThis.fetch;
  const body = interruptedStreamAfter({ type: 'text', content: 'partial' });
  globalThis.fetch = async () => new Response(body);
  try {
    const { streamChat } = await import('./api.ts');
    const events: unknown[] = [];
    await assert.rejects(() => streamChat({ message: 'hello' }, event => events.push(event)), error => {
      assert.ok(error instanceof Error);
      assert.equal(error.name, 'ApiStreamInterruptedError');
      assert.match(error.message, /接收回复时连接断了/);
      assert.doesNotMatch(error.message, /network error/);
      return true;
    });
    assert.deepEqual(events, [{ type: 'text', content: 'partial' }]);
    assert.equal(body.locked, false);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('a disconnected response body cannot undo a terminal chat event', async () => {
  const originalFetch = globalThis.fetch;
  const { streamChat } = await import('./api.ts');
  try {
    for (const terminal of [
      { type: 'done', session_id: 'session-1', tokens: null },
      { type: 'stopped' },
      { type: 'error', message: 'provider failed' },
    ]) {
      const body = interruptedStreamAfter(terminal);
      globalThis.fetch = async () => new Response(body);
      const events: unknown[] = [];
      await streamChat({ message: 'hello' }, event => events.push(event));
      assert.deepEqual(events, [terminal]);
      assert.equal(body.locked, false);
    }
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('an aborted chat response body stays an abort', async () => {
  const originalFetch = globalThis.fetch;
  const abort = new DOMException('aborted', 'AbortError');
  const body = interruptedStreamAfter({ type: 'text', content: 'partial' }, abort);
  globalThis.fetch = async () => new Response(body);
  try {
    const { streamChat } = await import('./api.ts');
    await assert.rejects(() => streamChat({ message: 'hello' }, () => {}), error => error === abort);
    assert.equal(body.locked, false);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

function interruptedStreamAfter(event: object, failure: Error = new TypeError('network error')): ReadableStream<Uint8Array> {
  let sent = false;
  return new ReadableStream<Uint8Array>({
    pull(controller) {
      if (sent) {
        controller.error(failure);
        return;
      }
      sent = true;
      controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(event)}\n\n`));
    },
  }, { highWaterMark: 0 });
}

test('cancelDetachedChat aborts the local stream and uses the existing stop protocol', async () => {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    return new Response(null, { status: 200 });
  }) as typeof fetch;

  try {
    const { cancelDetachedChat } = await import('./api.ts');
    const controller = new AbortController();
    await cancelDetachedChat('request-1', controller);

    assert.equal(controller.signal.aborted, true);
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, '/chat/stop');
    assert.deepEqual(JSON.parse(String(calls[0].init?.body)), {
      session_id: 'request-1',
    });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('getActiveChatSessions reads the authoritative detached chat registry', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL) => {
    assert.equal(String(url), '/chat/active');
    return new Response(JSON.stringify(['session-1', 'session-2']), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  }) as typeof fetch;

  try {
    const { getActiveChatSessions } = await import('./api.ts');
    assert.deepEqual(await getActiveChatSessions(), ['session-1', 'session-2']);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

/** Serve every request with this one response, for the length of `body`. */
async function serving<T>(status: number, text: string, contentType: string, body: () => Promise<T>): Promise<T> {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () =>
    new Response(text, { status, headers: { 'Content-Type': contentType } })) as typeof fetch;
  try {
    return await body();
  } finally {
    globalThis.fetch = originalFetch;
  }
}

test('a failed request throws with what the daemon said instead of reading the error as data', async () => {
  const api = await import('./api.ts');
  const calls: Array<[string, () => Promise<unknown>]> = [
    ['getConfig', () => api.getConfig()],
    ['listSessions', () => api.listSessions()],
    ['getProject', () => api.getProject()],
    ['getSkills', () => api.getSkills()],
    ['listDir', () => api.listDir('/w')],
    ['searchFiles', () => api.searchFiles('/w', 'x')],
    ['changeDir', () => api.changeDir('/w')],
  ];
  for (const [name, call] of calls) {
    await serving(500, '{"error":"disk on fire"}', 'application/json', async () => {
      await assert.rejects(call, (e: unknown) => {
        assert.ok(e instanceof api.ApiCallError, name);
        assert.equal((e as InstanceType<typeof api.ApiCallError>).status, 500, name);
        assert.match((e as Error).message, /disk on fire/, name);
        return true;
      });
    });
  }
  // A proxy's HTML error page is a status, not a JSON parse error.
  await serving(502, '<html>Bad Gateway</html>', 'text/html', async () => {
    await assert.rejects(() => api.getConfig(), /HTTP 502/);
  });
});

test('a permission answer that did not land throws; one whose question is gone does not', async () => {
  const api = await import('./api.ts');
  await serving(500, '{"error":"boom"}', 'application/json', async () => {
    await assert.rejects(() => api.respondPermission('s1', 'allow', 'bash'), /boom/);
  });
  await serving(
    200,
    '{"success":false,"error":"no pending permission for session"}',
    'application/json',
    async () => {
      const r = await api.respondPermission('s1', 'allow', 'bash');
      assert.equal(r.success, false);
    },
  );
});

test('what the daemon said in a failure reaches the error, in whichever shape it said it', async () => {
  const api = await import('./api.ts');
  const make = (status: number, text: string, statusText = '') =>
    new Response(text, { status, statusText });
  // `{error, code}` — most routes.
  let e = await api.failure(make(409, '{"error":"This session already has an active chat operation","code":"session_busy"}', 'Conflict'));
  assert.equal(e.message, 'This session already has an active chat operation');
  assert.equal(e.status, 409);
  assert.equal(e.code, 'session_busy');
  // A bare JSON string — `/sessions/resolve/:id` names the duplicated buckets this way.
  e = await api.failure(make(409, JSON.stringify('session query "abc" is ambiguous across 2 locations: abc (bucket 1111111111111111), abc (bucket 2222222222222222)')));
  assert.match(e.message, /ambiguous across 2 locations/);
  assert.match(e.message, /2222222222222222/);
  // A proxy's HTML page: the status, not the markup.
  e = await api.failure(make(502, '<html><body>Bad Gateway</body></html>'));
  assert.doesNotMatch(e.message, /<html/);
  assert.match(e.message, /HTTP 502/);
});

test('a chat refused with 409 says why, not only the status', async () => {
  const api = await import('./api.ts');
  await serving(
    409,
    '{"success":false,"error":"This session already has an active chat operation","code":"session_busy","retryable":true}',
    'application/json',
    async () => {
      await assert.rejects(
        () => api.streamChat({ message: 'hi' } as Parameters<typeof api.streamChat>[0], () => undefined),
        /already has an active chat operation/,
      );
    },
  );
});

test('a live switch to a session held elsewhere says which copy it opened', async () => {
  const api = await import('./api.ts');
  await serving(
    200,
    '{"ok":true,"session_id":"copy-1","forked_from":"orig-1"}',
    'application/json',
    async () => {
      assert.deepEqual(await api.postLiveSwitchSession('orig-1'), {
        ok: true,
        activeTurn: false,
        error: undefined,
        sessionId: 'copy-1',
        forkedFrom: 'orig-1',
      });
    },
  );
});

test('a queued message is acted on in the session it is queued in', async () => {
  const originalFetch = globalThis.fetch;
  try {
    const { postLiveQueueAction } = await import('./api.ts');
    let body: unknown;
    globalThis.fetch = (async (_url: RequestInfo | URL, init?: RequestInit) => {
      body = JSON.parse(String(init?.body));
      return new Response('{"applied":true}', { status: 200 });
    }) as typeof fetch;
    assert.equal(await postLiveQueueAction('web-1', 'steer', 'session-b'), true);
    assert.deepEqual(body, { client_input_id: 'web-1', action: 'steer', session_id: 'session-b' });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('a live switch with nothing running yet leaves it to the stream to start the session', async () => {
  const api = await import('./api.ts');
  await serving(200, '{"ok":false,"active_turn":false,"code":"unbound","error":"Could not switch to this session"}', 'application/json', async () => {
    assert.deepEqual(await api.postLiveSwitchSession('s1'), { ok: true, activeTurn: false });
  });
});

test('a live switch says whose stream announces it, if any does', async () => {
  const api = await import('./api.ts');
  for (const [moved, expected] of [['"left-1"', 'left-1'], ['null', undefined]] as const) {
    await serving(200, `{"ok":true,"session_id":"s-1","forked_from":null,"moved_from":${moved}}`, 'application/json', async () => {
      assert.equal((await api.postLiveSwitchSession('s-1')).movedFrom, expected);
    });
  }
});

test('config reload returns pending or invalid live application separately from persistence', async () => {
  const originalFetch = globalThis.fetch;
  try {
    const { postConfigReload } = await import('./api.ts');
    for (const status of ['pending', 'invalid', 'failed', 'reloaded']) {
      globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
        assert.equal(String(url), '/config/reload');
        assert.equal(init?.method, 'POST');
        return new Response(JSON.stringify({
          providers: [],
          live_provider_sync: { status, provider: 'test', message: 'saved configuration status' },
        }), { status: 200 });
      }) as typeof fetch;
      const result = await postConfigReload();
      assert.equal(result.live_provider_sync?.status, status);
      assert.equal(result.live_provider_sync?.provider, 'test');
    }
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('reasoning effort sends xhigh and exposes active-turn rejection for a visible hint', async () => {
  const originalFetch = globalThis.fetch;
  try {
    const { postLiveReasoningEffort, ReasoningEffortError } = await import('./api.ts');
    globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
      assert.equal(String(url), '/live/reasoning_effort');
      assert.deepEqual(JSON.parse(String(init?.body)), { reasoning_effort: 'xhigh', provider: 'custom/model' });
      return new Response(JSON.stringify({ ok: true }), { status: 200 });
    }) as typeof fetch;
    await postLiveReasoningEffort('xhigh', 'custom/model');
    globalThis.fetch = (async () => new Response(JSON.stringify({ ok: false, active_turn: true, error: 'busy' }), { status: 200 })) as typeof fetch;
    await assert.rejects(postLiveReasoningEffort('high'), (error: unknown) => error instanceof ReasoningEffortError && error.activeTurn);
    globalThis.fetch = (async () => new Response(JSON.stringify({ ok: false, error: 'unsupported' }), { status: 400 })) as typeof fetch;
    await assert.rejects(postLiveReasoningEffort('xhigh'), (error: unknown) => error instanceof ReasoningEffortError && !error.activeTurn);
  } finally { globalThis.fetch = originalFetch; }
});


test('unavailable history is opt-in and remains available for read-only retrieval', async () => {
  const calls: string[] = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL) => {
    calls.push(String(url));
    return new Response('[]', { status: 200 });
  }) as typeof fetch;
  try {
    const { searchSessions } = await import('./api.ts');
    await searchSessions('automation');
    await searchSessions('', true);
    assert.deepEqual(calls, [
      '/sessions/search?q=automation',
      '/sessions/search?q=&include_unavailable=true',
    ]);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('discoverLocalPackages streams found packages and the final scan summary', async () => {
  const calls: string[] = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL) => {
    calls.push(String(url));
    return new Response(
      'data: {"type":"found","package":{"path":"/sdcard/Download/cpython.tar.gz","name":"cpython","version":"3.12","description":"Python","size_bytes":123}}\n\n' +
        'data: {"type":"done","directories":4,"archives":2,"skipped":1,"truncated":false}\n\n',
      { status: 200, headers: { 'Content-Type': 'text/event-stream' } },
    );
  }) as typeof fetch;

  try {
    const { discoverLocalPackages } = await import('./api.ts');
    const events: Array<{ type: string }> = [];
    await discoverLocalPackages((event: { type: string }) => events.push(event));
    assert.deepEqual(calls, ['/packages/discover/stream']);
    assert.deepEqual(events.map((event) => event.type), ['found', 'done']);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('live stream unlocks its body on normal close and failed reads', async () => {
  const originalFetch = globalThis.fetch;
  try {
    const { streamLive } = await import('./api.ts');
    for (const fail of [false, true]) {
      const body = new ReadableStream<Uint8Array>({ start(controller) {
        if (fail) controller.error(new Error('disconnected'));
        else { controller.enqueue(new TextEncoder().encode('data: {"type":"text","content":"hello"}\n\n')); controller.close(); }
      } });
      globalThis.fetch = (async () => new Response(body)) as typeof fetch;
      const events: unknown[] = [];
      if (fail) await assert.rejects(streamLive(e => events.push(e)), { name: 'ApiStreamInterruptedError' });
      else { await streamLive(e => events.push(e)); assert.equal(events.length, 1); }
      assert.equal(body.locked, false);
    }
  } finally { globalThis.fetch = originalFetch; }
});


test('live stream cancels and unlocks a still-open body when its activity observer fails', async () => {
  const originalFetch = globalThis.fetch;
  let cancelled = false;
  const body = new ReadableStream<Uint8Array>({
    start(controller) { controller.enqueue(new TextEncoder().encode(': ping\n\n')); },
    cancel() { cancelled = true; },
  });
  globalThis.fetch = (async () => new Response(body)) as typeof fetch;
  try {
    const { streamLive } = await import('./api.ts');
    await assert.rejects(streamLive(() => {}, undefined, 'session', () => { throw new Error('observer failed'); }), /observer failed/);
    assert.equal(cancelled, true);
    assert.equal(body.locked, false);
  } finally { globalThis.fetch = originalFetch; }
});


test('live dispatch failures cancel the old body instead of leaving a falsely healthy stream', async () => {
  const originalFetch = globalThis.fetch;
  let cancelled = false;
  const body = new ReadableStream<Uint8Array>({
    start(controller) { controller.enqueue(new TextEncoder().encode('data: {"type":"text","content":"hello"}\n\n')); },
    cancel() { cancelled = true; },
  });
  globalThis.fetch = (async () => new Response(body)) as typeof fetch;
  try {
    const { streamLive } = await import('./api.ts');
    await assert.rejects(streamLive(() => { throw new Error('dispatch failed'); }), /dispatch failed/);
    assert.equal(cancelled, true); assert.equal(body.locked, false);
  } finally { globalThis.fetch = originalFetch; }
});

test('workbench reports HTML fallback with an actionable diagnostic', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = async () => new Response('<html>SPA</html>', { headers: { 'Content-Type': 'text/html; charset=utf-8' } });
  try {
    const { workbenchRequest } = await import('./api.ts');
    await assert.rejects(workbenchRequest('files?session_id=test&path='), (error: unknown) => {
      assert.equal((error as { code: string }).code, 'unexpected_html');
      assert.match(String(error), /检查地址和配对/);
      assert.doesNotMatch(String(error), /<html>/);
      return true;
    });
  } finally { globalThis.fetch = originalFetch; }
});

test('live session switch preserves the server rejection diagnostic', async () => {
  const api = await import('./api.ts');
  await serving(409, '{"error":"Session is open in another terminal","code":"session_in_use"}', 'application/json', async () => {
    await assert.rejects(api.postLiveSwitchSession('occupied'), (error: unknown) => {
      assert.equal((error as { code: string }).code, 'session_in_use');
      assert.match(String(error), /another terminal/);
      return true;
    });
  });
});

test('persona inspection scopes the live read and propagates a stale-session rejection', async () => {
  const originalFetch = globalThis.fetch;
  let body: unknown;
  globalThis.fetch = (async (url, init) => {
    assert.equal(String(url), '/live/persona');
    body = JSON.parse(String(init?.body));
    return new Response(JSON.stringify({persona:{source:'explicit',appended:true,text:'原文\nAPPEND'}}), {status:200});
  }) as typeof fetch;
  try {
    const {getLivePersona} = await import('./api.ts');
    assert.equal((await getLivePersona('session-a')).persona?.text, '原文\nAPPEND');
    assert.deepEqual(body, {session_id:'session-a'});
    globalThis.fetch = (async () => new Response('{"error":"StaleBinding"}', {status:409})) as typeof fetch;
    await assert.rejects(getLivePersona('session-b'));
  } finally { globalThis.fetch = originalFetch; }
});

test('follow-up management scopes the explicit preset to its session', async () => {
  const originalFetch = globalThis.fetch;
  const calls: unknown[] = [];
  globalThis.fetch = (async (url, init) => {
    assert.equal(String(url), '/live/followup');
    calls.push(JSON.parse(String(init?.body)));
    return new Response('{"prompt":"review once","current_task":true}', {status:200});
  }) as typeof fetch;
  try {
    const {followUp} = await import('./api.ts');
    assert.equal((await followUp('session-a','set review once')).prompt, 'review once');
    assert.deepEqual(calls, [{session_id:'session-a',args:'set review once'}]);
    globalThis.fetch = (async () => new Response('{"error":"StaleBinding"}', {status:409})) as typeof fetch;
    await assert.rejects(followUp('session-b','clear'));
  } finally { globalThis.fetch = originalFetch; }
});

test('mode switches preserve independent selection context and explicit API-default effort', async () => {
  const originalFetch=globalThis.fetch;
  let submitted: unknown;
  globalThis.fetch=async (_url,init)=>{
    submitted=JSON.parse(String(init?.body));
    return Response.json({ok:true,mode:'plan',selection:{model:'planner',reasoning_effort:'high'}});
  };
  try {
    const {postModeSelection}=await import('./api.ts');
    const result=await postModeSelection('plan',{independent:true,previous_mode:'build',current_model:{model:'fast',reasoning_effort:null},running:false});
    assert.deepEqual(result.selection,{model:'planner',reasoning_effort:'high'});
    assert.deepEqual(submitted,{mode:'plan',independent:true,previous_mode:'build',current_model:{model:'fast',reasoning_effort:null},running:false,persist:true});
  }finally{globalThis.fetch=originalFetch;}
});


test('git branch lookup encodes the checkout path and forwards auth and cancellation', async () => {
  const original = globalThis.fetch;
  const controller = new AbortController();
  let captured: { url: string; init?: RequestInit } | null = null;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    captured = { url: String(url), init };
    return new Response(JSON.stringify({ working_dir: '/work/a b&c', branch: 'feature/example' }), { status: 200 });
  }) as typeof fetch;
  try {
    const { getGitBranch } = await import('./api.ts');
    assert.equal((await getGitBranch('/work/a b&c', controller.signal)).branch, 'feature/example');
    assert.equal(captured!.url, '/project/git-branch?dir=%2Fwork%2Fa%20b%26c');
    assert.equal((captured!.init!.headers as Record<string, string>).Authorization, 'Bearer test-token');
    assert.ok(captured!.init!.signal);
  } finally { globalThis.fetch = original; }
});

test('MCP trust echoes the exact displayed project and preserves a saved trust on reload failure', async () => {
  const original = globalThis.fetch;
  const project = '/work/other project & tools';
  const requests: Array<{ url: string; init?: RequestInit }> = [];
  globalThis.fetch = async (url, init) => {
    requests.push({ url: String(url), init });
    return Response.json(String(url) === '/mcp/status'
      ? { working_dir: project, servers: [], blocked: ['private'] }
      : { ok: false, trusted: true });
  };
  try {
    const { getMcpStatus, postLiveMcpTrust } = await import('./api.ts');
    const status = await getMcpStatus();
    assert.equal(status.working_dir, project);
    const result = await postLiveMcpTrust(status.working_dir!);
    assert.deepEqual(result, { ok: false, trusted: true });
    assert.equal(requests[1].url, '/live/mcp/trust');
    assert.equal(requests[1].init?.method, 'POST');
    assert.deepEqual(JSON.parse(String(requests[1].init?.body)), { working_dir: project });
    assert.equal(new Headers(requests[1].init?.headers).get('Content-Type'), 'application/json');
  } finally { globalThis.fetch = original; }
});

test('HTTP refusals preserve daemon messages and codes across API domains', async () => {
  const originalFetch = globalThis.fetch;
  const api = await import('./api.ts');
  const requests: Array<() => Promise<unknown>> = [
    () => api.getModels(), () => api.getProjects(),
    () => api.listProjectSessions('project'), () => api.searchSessions('query'),
    () => api.createSession('/workspace'), () => api.renameSession('project', 'session', 'name'),
    () => api.listDir('/workspace'), () => api.mkdir('/workspace/new'),
    () => api.openWorkspaceFile('file.ts'), () => api.startTunnelRelay(),
    () => api.getMcpStatus(), () => api.postLiveMcpTrust('/workspace'),
    () => api.stopChat('request'), () => api.getSession('project', 'session'),
    () => api.postLiveProvider('provider'), () => api.postLiveReasoningEffort('high'),
    () => api.streamChat({ message: 'hi' }, () => {}), () => api.streamLive(() => {}),
  ];
  try {
    for (const request of requests) {
      globalThis.fetch = (async () => Response.json({ error: 'daemon explanation', code: 'test_refusal', active_turn: true }, { status: 409 })) as typeof fetch;
      await assert.rejects(request, (error: unknown) => {
        assert.ok(error instanceof api.ApiCallError);
        assert.equal(error.message, 'daemon explanation');
        assert.equal(error.status, 409);
        assert.equal(error.code, 'test_refusal');
        if (error instanceof api.ReasoningEffortError) assert.equal(error.activeTurn, true);
        return true;
      });
    }
  } finally { globalThis.fetch = originalFetch; }
});

test('legacy endpoints share string, text and HTML refusal handling', async () => {
  const originalFetch = globalThis.fetch;
  const { mkdir, ApiCallError } = await import('./api.ts');
  try {
    for (const [body, message] of [
      [JSON.stringify('ambiguous directory'), 'ambiguous directory'],
      ['access denied', 'access denied'],
      ['<html>proxy failed</html>', 'HTTP 502'],
    ]) {
      globalThis.fetch = (async () => new Response(body, { status: 502 })) as typeof fetch;
      await assert.rejects(mkdir('/workspace'), (error: unknown) => {
        assert.ok(error instanceof ApiCallError);
        assert.ok(error.message.includes(message));
        assert.equal(error.status, 502);
        return true;
      });
    }
  } finally { globalThis.fetch = originalFetch; }
});

test('both SSE consumers handle split UTF-8, heartbeats and malformed blocks', async () => {
  const originalFetch = globalThis.fetch;
  const api = await import('./api.ts');
  try {
    for (const live of [false, true]) {
      const bytes = new TextEncoder().encode(': heartbeat\n\ndata: invalid\n\ndata:\n\nevent: message\ndata: {"type":"text","content":"中文"}\n\ndata: {"type":"stopped"}\n\n');
      const body = new ReadableStream<Uint8Array>({ start(controller) {
        // Split in the middle of both UTF-8 characters and SSE delimiters.
        for (const byte of bytes) controller.enqueue(Uint8Array.of(byte));
        controller.close();
      } });
      globalThis.fetch = (async () => new Response(body)) as typeof fetch;
      const events: unknown[] = [];
      let activity = 0;
      if (live) await api.streamLive(e => events.push(e), undefined, undefined, () => activity++);
      else await api.streamChat({ message: 'hi' }, e => events.push(e));
      assert.deepEqual(events, [{ type: 'text', content: '中文' }, { type: 'stopped' }]);
      if (live) assert.equal(activity, bytes.length);
      assert.equal(body.locked, false);
    }
  } finally { globalThis.fetch = originalFetch; }
});

test('SSE consumers retain their existing EOF and dispatch policies', async () => {
  const originalFetch = globalThis.fetch;
  const api = await import('./api.ts');
  try {
    globalThis.fetch = (async () => new Response('data: {"type":"stopped"}')) as typeof fetch;
    const chat: unknown[] = [];
    await api.streamChat({ message: 'hi' }, e => chat.push(e));
    assert.deepEqual(chat, [{ type: 'stopped' }]);
    const live: unknown[] = [];
    await api.streamLive(e => live.push(e));
    assert.deepEqual(live, []);
    // Chat historically isolates callback errors while retaining its terminal.
    await api.streamChat({ message: 'hi' }, () => { throw new Error('observer failed'); });
    const controller = new AbortController();
    controller.abort();
    await assert.rejects(api.streamChat({ message: 'hi' }, () => {}, controller.signal), { name: 'AbortError' });
  } finally { globalThis.fetch = originalFetch; }
});

test('void API successes do not require a JSON response body', async () => {
  const originalFetch = globalThis.fetch;
  const api = await import('./api.ts');
  globalThis.fetch = (async () => new Response(null, { status: 204 })) as typeof fetch;
  try {
    await api.stopChat('request');
    await api.renameSession('project', 'session', 'name');
    await api.deleteSession('project', 'session');
    await api.deleteProject('project');
    await api.openWorkspaceFile('file.ts', 'session');
  } finally { globalThis.fetch = originalFetch; }
});


test('chat permission answers echo tool and one-shot approval identities', async () => {
  const originalFetch = globalThis.fetch;
  let body: unknown;
  globalThis.fetch = (async (_url: RequestInfo | URL, init?: RequestInit) => {
    body = JSON.parse(String(init?.body));
    return new Response('{"success":true}', { status: 200 });
  }) as typeof fetch;
  try {
    const { respondPermission } = await import('./api.ts');
    await respondPermission('session', 'allow', 'mcp__browser-use__browser_click', 'call', 'approval');
    assert.deepEqual(body, {session_id:'session',decision:'allow',tool_name:'mcp__browser-use__browser_click',call_id:'call',approval_id:'approval'});
  } finally { globalThis.fetch = originalFetch; }
});

test('live approval answers carry the one-shot request identity', async () => {
  const originalFetch = globalThis.fetch;
  let body: unknown;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    assert.equal(String(url), '/live/permission');
    body = JSON.parse(String(init?.body));
    return new Response('{"accepted":false}', { status: 200 });
  }) as typeof fetch;
  try {
    const { postLivePermission } = await import('./api.ts');
    assert.deepEqual(await postLivePermission('allow_persist', 'mcp__s__tool', 'call-1', 'approval-1'), { accepted: false });
    assert.deepEqual(body, { decision: 'allow_persist', tool_name: 'mcp__s__tool', call_id: 'call-1', approval_id: 'approval-1' });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

/// The answers name the session they are about.
///
/// A pending request's id is counted per runtime, so two sessions can hold the
/// same number — an answer without the session would go to whichever session
/// held that number first. Losing the session silently turns that into
/// "answered the wrong session", so the pass-through is pinned here.
test('live answers name the session they are about', async () => {
  const originalFetch = globalThis.fetch;
  const bodies: unknown[] = [];
  globalThis.fetch = (async (_url: RequestInfo | URL, init?: RequestInit) => {
    bodies.push(JSON.parse(String(init?.body)));
    return new Response('{"accepted":true,"released":true}', { status: 200 });
  }) as typeof fetch;
  try {
    const { postLivePermission, postLiveUserInput, postLiveStop } = await import('./api.ts');
    await postLivePermission('allow', 'mcp__s__tool', 'call-1', 'approval-1', 'session-a');
    await postLiveUserInput({ request_id: 42, declined: false, selected: [], text: null }, 'session-a');
    await postLiveStop('session-a');
    assert.deepEqual(bodies[0], {
      decision: 'allow',
      tool_name: 'mcp__s__tool',
      call_id: 'call-1',
      approval_id: 'approval-1',
      session_id: 'session-a',
    });
    assert.deepEqual(bodies[1], {
      request_id: 42,
      declined: false,
      selected: [],
      text: null,
      session_id: 'session-a',
    });
    assert.deepEqual(bodies[2], { session_id: 'session-a' });
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('SSE limits each UTF-8 event, cancels on overflow, and retains prior events', async () => {
  const originalFetch = globalThis.fetch;
  const { streamChat, streamLive, SseEventTooLargeError } = await import('./api.ts');
  const encoder = new TextEncoder();
  const first = encoder.encode('data: {"type":"text","content":"ok"}\n\n');
  const limit = 32 * 1024 * 1024;
  const prefix = encoder.encode('data: ');
  // The event exceeds the byte budget while its UTF-16 length is much smaller.
  const largePart = encoder.encode('界'.repeat(Math.floor(limit / 6) + 1));
  const delimitedPart = new Uint8Array(largePart.length + 2);
  delimitedPart.set(largePart);
  delimitedPart.set(encoder.encode('\n\n'), largePart.length);
  try {
    for (const [live, terminated] of [[false, true], [true, false]]) {
      let cancelled = false;
      const body = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(first);
          controller.enqueue(prefix);
          controller.enqueue(largePart);
          controller.enqueue(terminated ? delimitedPart : largePart);
        },
        cancel() { cancelled = true; },
      });
      globalThis.fetch = (async () => new Response(body)) as typeof fetch;
      const events: unknown[] = [];
      const stream = live
        ? streamLive(event => events.push(event))
        : streamChat({ message: 'hi' }, event => events.push(event));
      await assert.rejects(stream, SseEventTooLargeError);
      assert.deepEqual(events, [{ type: 'text', content: 'ok' }]);
      assert.equal(cancelled, true);
      assert.equal(body.locked, false);
    }
  } finally { globalThis.fetch = originalFetch; }
});

test('SSE accepts a maximum-sized event with a split delimiter and multiple events in one chunk', async () => {
  const originalFetch = globalThis.fetch;
  const { streamChat } = await import('./api.ts');
  const limit = 32 * 1024 * 1024;
  const firstEvent = 'data: {"type":"text","content":"ok"}';
  const secondEvent = 'data: {"type":"stopped"}';
  const encoder = new TextEncoder();
  const chunk = encoder.encode(firstEvent.padEnd(limit) + '\n');
  const body = new ReadableStream<Uint8Array>({ start(controller) {
    controller.enqueue(chunk);
    controller.enqueue(encoder.encode('\n' + firstEvent + '\n\n' + secondEvent));
    controller.close();
  } });
  globalThis.fetch = (async () => new Response(body)) as typeof fetch;
  try {
    const events: unknown[] = [];
    await streamChat({ message: 'hi' }, event => events.push(event));
    assert.deepEqual(events, [
      { type: 'text', content: 'ok' }, { type: 'text', content: 'ok' }, { type: 'stopped' },
    ]);
  } finally { globalThis.fetch = originalFetch; }
});

test('streamChat keeps its authoritative terminal if later SSE data exceeds the limit', async () => {
  const originalFetch = globalThis.fetch;
  const { streamChat } = await import('./api.ts');
  const encoder = new TextEncoder();
  let cancelled = false;
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(encoder.encode('data: {"type":"stopped"}\n\n'));
      controller.enqueue(new Uint8Array(32 * 1024 * 1024 + 1));
    },
    cancel() { cancelled = true; },
  });
  globalThis.fetch = (async () => new Response(body)) as typeof fetch;
  try {
    const events: unknown[] = [];
    await streamChat({ message: 'hi' }, event => events.push(event));
    assert.deepEqual(events, [{ type: 'stopped' }]);
    assert.equal(cancelled, true);
  } finally { globalThis.fetch = originalFetch; }
});

test('removing a Git credential names the account, not only the host', async () => {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    return new Response('{"success":true,"removed":true}', { status: 200 });
  }) as typeof fetch;

  try {
    const { removeGitCredential } = await import('./api.ts');
    assert.equal(await removeGitCredential('git.example:8443', 'jo+ci@example'), true);
    assert.equal(calls[0].url, '/git/credentials/git.example%3A8443?username=jo%2Bci%40example');
    assert.equal(calls[0].init?.method, 'DELETE');
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('/chat keeps delivering after a diagnostic and requires a terminal for subsequent output', async () => {
  const originalFetch = globalThis.fetch;
  const { streamChat } = await import('./api.ts');
  const frames = [{ type: 'turn_started' }, { type: 'error', message: 'recovering' }, { type: 'text', content: 'more' }];
  const done = { type: 'done', session_id: 'session-1', stop_reason: 'stopped' };
  const encode = (events: object[]) => events.map(event => `data: ${JSON.stringify(event)}\n\n`).join('');
  try {
    const events: unknown[] = [];
    globalThis.fetch = async () => new Response(encode([...frames, done]));
    await streamChat({ message: 'hello' }, event => events.push(event));
    assert.deepEqual(events, [...frames, done]);
    for (const disconnected of [false, true]) {
      const bytes = new TextEncoder().encode(encode(frames));
      const body = new ReadableStream({
        start(controller) { controller.enqueue(bytes); },
        pull(controller) { if (disconnected) controller.error(new TypeError('disconnected')); else controller.close(); },
      }, { highWaterMark: 0 });
      globalThis.fetch = async () => new Response(body);
      const partial: unknown[] = [];
      await assert.rejects(streamChat({ message: 'hello' }, event => partial.push(event)), { name: 'ApiStreamInterruptedError' });
      assert.deepEqual(partial, frames);
      assert.equal(body.locked, false);
    }
  } finally { globalThis.fetch = originalFetch; }
});

test('mode reads distinguish independent defaults and named live sessions', async () => {
  const original = globalThis.fetch;
  const urls: string[] = [];
  globalThis.fetch = async url => {
    urls.push(String(url));
    return Response.json({ok:true, mode:'plan'});
  };
  try {
    const {getApprovalMode} = await import('./api.ts');
    assert.equal(await getApprovalMode('new/tab', true), 'plan');
    await getApprovalMode('terminal');
    await getApprovalMode(null, true);
    assert.deepEqual(urls, [
      '/approval_mode?session_id=new%2Ftab&independent=true',
      '/approval_mode?session_id=terminal',
      '/approval_mode?independent=true',
    ]);
  } finally { globalThis.fetch = original; }
});

test('an independent running turn requires its own positive mode receipt', async () => {
  const original = globalThis.fetch;
  const context = {independent:true, session_id:'B', request_id:'turn-B', running:true, persist:false};
  try {
    const {postModeSelection, RunningModeUnchanged} = await import('./api.ts');
    for (const receipt of [
      {ok:true, mode:'bypass', running_unchanged:['B']},
      {ok:false, mode:'build', applied_to:'unchanged', running_unchanged:['B']},
      {ok:true, mode:'bypass', applied_to:'next_chat'},
      {ok:true, mode:'bypass'},
    ]) {
      globalThis.fetch = async () => Response.json(receipt);
      await assert.rejects(postModeSelection('bypass', context), RunningModeUnchanged);
    }
    globalThis.fetch = async (_, init) => {
      assert.deepEqual(JSON.parse(String(init?.body)), {mode:'bypass', ...context});
      return Response.json({ok:true, mode:'accept_edits', applied_to:'running_chat'});
    };
    assert.equal((await postModeSelection('bypass', context)).mode, 'accept_edits');
  } finally { globalThis.fetch = original; }
});
