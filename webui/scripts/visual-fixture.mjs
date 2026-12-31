// Synthetic WebUI used to look at the page: no daemon, no provider, no user session.
//   node scripts/visual-fixture.mjs [--dist=DIR] [--out=DIR]   screenshots of the main surfaces
//   node scripts/visual-fixture.mjs --serve[=PORT]             leave the page up to click through
import { createServer } from 'node:http';
import { json as readJson } from 'node:stream/consumers';
import { readFile, mkdir } from 'node:fs/promises';
import { resolve, extname, sep } from 'node:path';
import { e2eLaunch } from './e2e-launch.mjs';

const arg = name => process.argv.find(a => a === `--${name}` || a.startsWith(`--${name}=`));
const value = (name, fallback) => arg(name)?.split('=')[1] ?? fallback;
const root = resolve(value('dist', resolve(import.meta.dirname, '../dist')));
const out = resolve(value('out', '/tmp/atomcode-webui-shots'));

const now = Date.now();
const session = (id, name, project, ageMinutes, extra = {}) => ({
  id, name, working_dir: `/work/${project}`, project_hash: project,
  created_at: now - ageMinutes * 60000 - 600000, updated_at: now - ageMinutes * 60000, message_count: 6, ...extra,
});
const sessions = [
  session('s1', '修复登录页在窄屏下的溢出', 'shop-web', 2),
  session('s2', '给订单接口补上分页', 'shop-web', 95),
  session('s3', '调研 SSE 断线重连的退避策略，并给出一个足够长、会被截断的标题', 'shop-web', 1500),
  session('s4', '升级 tokio 到 1.44', 'gateway', 300),
  session('s5', '排查内存增长', 'gateway', 4400),
];
const projects = ['shop-web', 'gateway'].map(hash => ({
  hash, name: hash, working_dir: `/work/${hash}`, session_count: sessions.filter(s => s.project_hash === hash).length,
  created_at: now - 1e9, last_updated: now,
}));
const tool = (id, name, args) => ({ id, name, arguments: JSON.stringify(args) });
const result = (id, content, success = true) => ({ role: 'tool', content, tool_result: { call_id: id, success, summary: content.slice(0, 80) } });
const messages = [
  { role: 'user', content: '登录页在 360px 宽的屏幕上会横向滚动，帮我找到原因并修掉', source_seq: 1, created_at: now - 400000 },
  { role: 'assistant', content: '先看登录页的样式。', tool_calls: [tool('t1', 'read_file', { file_path: 'src/pages/Login.css' }), tool('t2', 'grep', { pattern: 'min-width', path: 'src' })] },
  result('t1', '.login-card { min-width: 420px; padding: 32px; }'),
  result('t2', 'src/pages/Login.css:3: min-width: 420px;'),
  { role: 'assistant', content: '', tool_calls: [tool('t3', 'edit_file', { file_path: 'src/pages/Login.css', old_string: 'min-width: 420px;', new_string: 'width: min(420px, 100%);' }), tool('t4', 'bash', { command: 'npm test -- login' })] },
  result('t3', 'Edited src/pages/Login.css'),
  result('t4', 'Test Files  2 passed (2)\n     Tests  11 passed (11)'),
  { role: 'assistant', created_at: now - 360000, content: [
    '原因是 `.login-card` 写死了 `min-width: 420px`，比屏幕还宽。已改为：', '',
    '```css', '.login-card {', '  width: min(420px, 100%);', '  padding: 32px;', '}', '```', '',
    '改动后的表现：', '', '| 宽度 | 改前 | 改后 |', '| --- | --- | --- |', '| 360px | 横向滚动 | 正常 |', '| 1280px | 正常 | 正常 |', '',
    '- 桌面端宽度不变', '- 登录相关的 **11 个测试**全部通过', '', '> 注册页用的是另一张卡片，没有同样的问题。',
  ].join('\n') },
  { role: 'user', content: '注册页也顺便检查一下', source_seq: 9, created_at: now - 120000 },
  { role: 'assistant', content: '注册页的卡片用的是 `max-width: 100%`，在 360px 下没有溢出，不需要改动。', created_at: now - 110000 },
];
const css = '/* 登录卡片 */\n.login-card {\n  width: min(420px, 100%);\n  padding: 32px;\n  color: #1f2328;\n}\n';
const diff = ['diff --git a/src/pages/Login.css b/src/pages/Login.css', '--- a/src/pages/Login.css', '+++ b/src/pages/Login.css', '@@ -1,6 +1,6 @@',
  ' /* 登录卡片 */', ' .login-card {', '-  min-width: 420px;', '+  width: min(420px, 100%);', '   padding: 32px;', '   color: #1f2328;', ' }', ''].join('\n');
const files = {
  '': [{ name: 'docs', directory: true }, { name: 'src', directory: true }, { name: 'package.json', directory: false }, { name: 'README.md', directory: false }],
  src: [{ name: 'pages', directory: true }, { name: 'main.ts', directory: false }],
  'src/pages': [{ name: 'Login.css', directory: false }, { name: 'Register.css', directory: false }],
};
const provider = (name, account, extra = {}) => ({ name, model: name, account, is_default: false, managed: account === 'atomgit', supports_vision: true, ...extra });
const levels = ['low', 'medium', 'high', 'xhigh', 'max'];
const config = { path: '/home/me/.atomcode/config.toml', notifications: { enabled: false },
  provider_accounts: [
    { id: 'atomgit', label: 'AtomGit', type: 'openai', preset_name: 'OpenAI', managed: true, has_api_key: true, base_url: 'https://llm-api.atomgit.com/v1' },
    { id: 'aliyun', label: 'Alibaba Cloud Token Plan', type: 'openai', managed: false, has_api_key: true, base_url: 'https://dashscope.example.com/v1' },
    { id: 'mine', label: 'my-gateway', type: 'openai', managed: false, custom: true, has_api_key: false, base_url: 'http://10.0.0.8:8000/v1' },
  ],
  providers: [
    provider('qwen4-35b-a3b', 'atomgit', { context_window: 1e6, reasoning_effort: 'auto' }),
    provider('deepseek-v4', 'atomgit', { context_window: 512e3, is_default: true, reasoning_effort_levels: ['low', 'high', 'max'] }),
    provider('lumen-alpha', 'atomgit', { context_window: 1e6, reasoning_effort_levels: levels }),
    provider('lumen-lite', 'atomgit', { context_window: 512e3 }),
    provider('qwen4-max', 'aliyun', { context_window: 256e3, reasoning_effort_levels: levels }),
    provider('local-coder', 'mine', { display_name: '本地模型', context_window: 128e3, supports_vision: false }),
  ] };
const model = { name: 'deepseek-v4', model: 'deepseek-v4', provider: 'deepseek', effort_levels: ['low', 'medium', 'high'] };

/** `history` replaces the sample conversation, e.g. with a long one to measure. */
export async function startFixture({ port = 0, history = messages, team = [] } = {}) {
  const clients = new Set();
  const server = createServer(async (req, res) => {
    const path = decodeURIComponent(new URL(req.url, 'http://localhost').pathname);
    const json = data => { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(data)); };
    if (path === '/live') {
      res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-store' });
      const id = new URL(req.url, 'http://localhost').searchParams.get('session_id') ?? 's1';
      const s = sessions.find(x => x.id === id) ?? sessions[0];
      res.write(`data: ${JSON.stringify({ type: 'snapshot', session_id: s.id, session_name: s.name, project_hash: s.project_hash, working_dir: s.working_dir, provider: 'deepseek', model: model.model, mode: 'build', messages: history })}\n\ndata: {"type":"state","running":false}\n\n`);
      clients.add(res); req.on('close', () => clients.delete(res)); return;
    }
    if (path.startsWith('/sessions/resolve/')) return json(sessions.find(s => s.id === path.split('/').pop()) ?? sessions[0]);
    if (/\/team\/[^/]+$/.test(path)) return json({ entries: [{ seq: 1, kind: 'assistant', text: '其他页面没有写死的宽度。' }], truncated: false });
    if (path.endsWith('/team')) return json(team);
    const inProject = path.match(/^\/projects\/([^/]+)\/sessions(?:\/([^/]+))?(\/.*)?$/);
    if (inProject) {
      const [, hash, id, rest] = inProject;
      if (!id) return json(sessions.filter(s => s.project_hash === hash));
      if (rest === '/transcript') return json({ session_id: id, turns: [] });
      return json({ ...(sessions.find(s => s.id === id) ?? sessions[0]), messages: history });
    }
    if (path === '/project') return json({ working_dir: '/work/shop-web', project_hash: 'shop-web' });
    if (path === '/projects') return json(projects);
    if (path === '/sessions') return json(sessions);
    if (path === '/config') return json(config);
    if (path === '/models') return json([model]);
    if (path === '/live/mode') return json({ mode: 'build' });
    if (path === '/live/switch_session') {
      const { session_id } = await readJson(req);
      return json({ ok: true, session_id });
    }
    if (path === '/skills') return json([{ name: 'review', description: 'Review the current diff' }, { name: 'release-notes', description: 'Draft release notes' },
      ...['npu-model-kit', 'docs-writer', 'data-tools'].flatMap((plugin, p) => Array.from({ length: 12 }, (_, i) => ({
        name: `${plugin}:${['adapt-agent', 'profiling', 'performance-tuning-guide', 'migration'][i % 4]}-${i + 1}`,
        description: p % 2 ? 'Use when a document has to be written, restructured or checked against a style guide before it is shared.' : '采集训练或推理过程的性能数据，分析算子耗时、调用栈与内存瓶颈，并给出后续调优建议。适用于迁移后的首次验证。' })))]);
    if (path === '/mcp/status') return json({ trusted: true, blocked: [], servers: [{ name: 'filesystem', status: 'connected', tool_count: 6 }, { name: 'issue-tracker', status: 'error', error: '连接 https://mcp.example.com/sse 失败：401 Unauthorized' }] });
    if (path === '/live/mcp/session') return json({ paused: false });
    if (path === '/project/git-branch') return json({ working_dir: '/work/shop-web', branch: 'fix/login-overflow' });
    if (path === '/command') return json({ kind: 'context', used_tokens: 29400, total_messages: 9, ctx_window: 128000, utilization: 0.23, ctx_name: model.model });
    if (path === '/workbench/files') return json(files[new URL(req.url, 'http://localhost').searchParams.get('path') ?? ''] ?? []);
    if (path === '/schedules') return json([{ revision: 'r1', registration: 'registered', running: false, next_run: null, task: { id: 'a1', title: '每日依赖检查', prompt: '检查过期依赖并给出升级建议', cwd: '/work/shop-web', schedule: { kind: 'daily', time: '09:00' }, permission_mode: 'plan', allow_unattended_auto: false, notify: 'important', enabled: true, created_at: 0 } }]);
    if (path === '/fs/search') return json({ path: '/work/shop-web', matches: [{ path: 'src/pages/Login.css', is_dir: false }] });
    if (path === '/workbench/preview') { res.setHeader('Content-Type', 'text/plain; charset=utf-8'); return res.end(css); }
    if (path === '/workbench/text') return json({ content: css, revision: '1' });
    if (path === '/workbench/git') return json([{ path: 'src/pages/Login.css', index: ' ', worktree: 'M', additions: 1, deletions: 1 }]);
    if (path === '/workbench/diff') return json({ diff });
    if (path === '/chat/active' || path.startsWith('/workbench/')) return json([]);
    try {
      const file = resolve(root, path === '/' ? 'index.html' : `.${path}`);
      if (!file.startsWith(root + sep)) throw new Error('path');
      const body = await readFile(file);
      res.setHeader('Content-Type', { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml' }[extname(file)] ?? 'application/octet-stream');
      res.end(body);
    } catch { res.writeHead(404); res.end(); }
  });
  await new Promise(done => server.listen(port, '127.0.0.1', done));
  return {
    url: `http://127.0.0.1:${server.address().port}`,
    emit: event => { for (const c of clients) c.write(`data: ${JSON.stringify(event)}\n\n`); },
    close: () => { for (const c of clients) c.end(); server.closeAllConnections(); server.close(); },
  };
}

const direct = process.argv[1] === import.meta.filename;
if (direct && arg('serve')) {
  const fixture = await startFixture({ port: Number(value('serve', 0)) });
  console.log(`${fixture.url}/            landing\n${fixture.url}/?sync=1&session=s1   conversation`);
} else if (direct) {
  await mkdir(out, { recursive: true });
  const fixture = await startFixture();
  const browser = await e2eLaunch({ executablePath: process.env.CONTEXT_BROWSER, headless: true });
  try {
    for (const theme of ['light', 'dark']) {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'zh-CN' });
      await context.addInitScript(t => {
        localStorage.setItem('atomcode.lang', 'zh');
        localStorage.setItem('atomcode.theme', t);
        localStorage.setItem('atomcode.onboarding.done', '1');
      }, theme);
      const page = await context.newPage();
      page.on('pageerror', error => { console.error('pageerror', error.message); process.exitCode = 1; });
      const shot = async name => { await page.waitForTimeout(350); await page.screenshot({ path: `${out}/${theme}-${name}.png` }); };
      await page.goto(`${fixture.url}/`);
      await page.waitForTimeout(900);
      await shot('landing');
      await page.goto(`${fixture.url}/?sync=1&session=s1`);
      await page.getByText('注册页也顺便检查一下').first().waitFor();
      await shot('chat');
      await page.locator('.turn-process-toggle').first().click();
      await page.locator('.messages-container').last().evaluate(el => { el.scrollTop = 0; });
      await shot('process');
      await page.locator('.session-info').waitFor();
      await shot('session-info');
      await page.locator('.session-info-toggle').click();
      for (const name of ['自动化任务', '技能', 'MCP']) {
        await page.locator('.sidebar-action').filter({ hasText: name }).click();
        await page.locator('.capability-page').waitFor();
        await shot({ 自动化任务: 'automation', 技能: 'skills', MCP: 'mcp' }[name]);
      }
      await page.locator('.capability-close').click();
      await page.locator('.sidebar-settings-btn').first().click();
      await page.locator('.settings-nav').waitFor();
      await shot('settings');
      await page.locator('.settings-nav').getByRole('button', { name: '模型', exact: true }).click();
      await shot('settings-model');
      await page.locator('.settings-nav').getByRole('button', { name: '通知', exact: true }).click();
      await shot('settings-notifications');
      await page.locator('.modal-close').click();
      await page.goto(`${fixture.url}/?sync=1&session=s1`);
      await page.getByText('注册页也顺便检查一下').first().waitFor();
      fixture.emit({ type: 'user', text: '跑一下完整测试' });
      fixture.emit({ type: 'state', running: true });
      fixture.emit({ type: 'text', content: '正在运行完整测试。' });
      fixture.emit({ type: 'tool_start', id: 'live1', name: 'bash', arguments: '{"command":"npm test"}' });
      await shot('running');
      await page.locator('.workbench-toggle').click();
      await shot('workspace-new-tab');
      await page.locator('.workbench nav').getByRole('button', { name: '文件', exact: true }).click();
      for (const name of ['src', 'pages']) await page.locator('.workbench-tree').getByRole('button', { name, exact: true }).click();
      await shot('workspace-files');
      await page.locator('.workbench-search input').fill('login');
      await page.locator('.workbench-results button').first().waitFor();
      await shot('workspace-search');
      await page.locator('.workbench-search input').press('Escape');
      await page.locator('.workbench-tree').getByRole('button', { name: 'Login.css' }).click();
      await page.locator('.code-line').first().waitFor();
      await shot('workspace-file');
      await page.locator('.workbench-file-mode').getByRole('button', { name: '编辑', exact: true }).click();
      await page.locator('.editor-numbers').waitFor();
      await page.locator('.workbench-editor textarea').evaluate(el => { el.focus(); el.setSelectionRange(20, 31); });
      await shot('workspace-edit');
      await page.locator('.workbench nav').getByRole('button', { name: '变更', exact: true }).click();
      await page.locator('.git-row-main').first().click();
      await page.locator('.diff-added').waitFor();
      await shot('workspace-changes');
      await page.setViewportSize({ width: 390, height: 844 });
      await shot('mobile-workspace');
      await page.getByRole('button', { name: '关闭工作区面板' }).click();
      await shot('mobile');
      await context.close();
    }
  } finally { await browser.close(); fixture.close(); }
  console.log(`Screenshots in ${out}`);
}
