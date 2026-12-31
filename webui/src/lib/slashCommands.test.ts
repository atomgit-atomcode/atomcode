import { test } from 'node:test';
import assert from 'node:assert';
import { messages } from '../i18n.ts';
import { parseSlashCommand } from './slashCommands.ts';

test('parses a bare command', () => {
  assert.deepEqual(parseSlashCommand('/plan'), { name: 'plan', arg: '' });
});

test('parses a command with an argument', () => {
  assert.deepEqual(parseSlashCommand('/cd ~/work/atomcode'), {
    name: 'cd',
    arg: '~/work/atomcode',
  });
});

test('trims leading whitespace and collapses arg whitespace', () => {
  assert.deepEqual(parseSlashCommand('  /model   glm-5.2  '), {
    name: 'model',
    arg: 'glm-5.2',
  });
});

test('returns null for non-command text', () => {
  assert.equal(parseSlashCommand('hello world'), null);
});

test('rejects a unix path (not a command)', () => {
  assert.equal(parseSlashCommand('/Users/me/file.txt'), null);
});

test('rejects a bare slash', () => {
  assert.equal(parseSlashCommand('/'), null);
});

test('allows colon and dash in names (mcp:foo, back-up)', () => {
  assert.deepEqual(parseSlashCommand('/mcp:status'), { name: 'mcp:status', arg: '' });
});

import {
  buildCommandMap,
  dispatchSlashCommand,
  FRONTEND_COMMANDS,
  buildHelpText,
  type SlashHandlers,
} from './slashCommands.ts';

function fakeHandlers(): { h: SlashHandlers; calls: string[] } {
  const calls: string[] = [];
  const h: SlashHandlers = {
    setMode: (m) => { calls.push(`setMode:${m}`); },
    openModelPicker: () => { calls.push('openModelPicker'); },
    setProvider: (n) => { calls.push(`setProvider:${n}`); },
    changeDir: (p) => { calls.push(`changeDir:${p}`); },
    openSessionSidebar: () => { calls.push('openSessionSidebar'); },
    reloadConfig: () => { calls.push('reloadConfig'); },
    openSlashSkillsMenu: () => { calls.push('openSlashSkillsMenu'); },
    notice: (t) => { calls.push(`notice:${t}`); },
    execServerCommand: (cmd, arg) => { calls.push(`exec:${cmd}:${arg}`); },
    t: (k) => k,
  };
  return { h, calls };
}

test('/plan switches mode via handler', async () => {
  const { h, calls } = fakeHandlers();
  const map = buildCommandMap(FRONTEND_COMMANDS);
  const r = await dispatchSlashCommand('/plan', map, h);
  assert.deepEqual(r, { handled: true });
  assert.deepEqual(calls, ['setMode:plan']);
});

test('/model with arg sets provider; bare /model opens picker', async () => {
  const map = buildCommandMap(FRONTEND_COMMANDS);
  const a = fakeHandlers();
  await dispatchSlashCommand('/model glm-5.2', map, a.h);
  assert.deepEqual(a.calls, ['setProvider:glm-5.2']);
  const b = fakeHandlers();
  await dispatchSlashCommand('/model', map, b.h);
  assert.deepEqual(b.calls, ['openModelPicker']);
});

test('/cd without arg emits a notice, does not change dir', async () => {
  const { h, calls } = fakeHandlers();
  const map = buildCommandMap(FRONTEND_COMMANDS);
  await dispatchSlashCommand('/cd', map, h);
  assert.equal(calls.length, 1);
  assert.match(calls[0], /^notice:/);
});

test('unknown command is not handled (falls through to chat)', async () => {
  const { h } = fakeHandlers();
  const map = buildCommandMap(FRONTEND_COMMANDS);
  const r = await dispatchSlashCommand('/definitely-not-a-command', map, h);
  assert.deepEqual(r, { handled: false, unknown: true });
});

test('non-command text is not handled', async () => {
  const { h } = fakeHandlers();
  const map = buildCommandMap(FRONTEND_COMMANDS);
  const r = await dispatchSlashCommand('just chatting', map, h);
  assert.deepEqual(r, { handled: false });
});

test('/help notice lists command names', async () => {
  const { h, calls } = fakeHandlers();
  const map = buildCommandMap(FRONTEND_COMMANDS);
  await dispatchSlashCommand('/help', map, h);
  assert.match(calls[0], /\/plan/);
  assert.match(calls[0], /\/model/);
});

import { buildSlashMenuItems, COMMON_COMMANDS } from './slashCommands.ts';

test('menu lists matching commands before skills', () => {
  const skills = [{ name: 'summarize', description: 'sum' }, { name: 'plan-trip', description: 'trip' }];
  const items = buildSlashMenuItems(FRONTEND_COMMANDS, skills, 'pl', (k) => k);
  // 'pl' 命中命令 plan 与 skill plan-trip；命令在前
  assert.equal(items[0].kind, 'command');
  assert.equal(items[0].name, 'plan');
  assert.ok(items.some((i) => i.kind === 'skill' && i.name === 'plan-trip'));
});

test('menu searches localized descriptions and puts names and aliases first', () => {
  const commands = [
    { name: 'exit', descKey: 'exit', run: () => {} },
    { name: 'session', aliases: ['new'], descKey: 'session', run: () => {} },
  ];
  const skills = [
    { name: 'resume', description: '打开工作区的新会话' },
    { name: 'workbench', display_name: 'New workbench' },
  ];
  const t = (key: string) => key === 'exit' ? 'Quit before starting a new session' : '新会话';
  assert.deepEqual(buildSlashMenuItems(commands, skills, 'NEW', t).map(item => item.name),
    ['session', 'workbench', 'exit']);
  assert.deepEqual(buildSlashMenuItems(commands, skills, '新会话', t).map(item => item.name),
    ['session', 'resume']);
  assert.deepEqual(buildSlashMenuItems(commands, skills, '新会话', t, true).map(item => item.name),
    ['resume']);
});

test('Chinese code review keyword completes to /review', () => {
  const items = buildSlashMenuItems(FRONTEND_COMMANDS, [], '代码审查',
    key => messages.zh[key as keyof typeof messages.zh]);
  assert.equal(items[0]?.name, 'review');
});

test('a bare slash offers the common commands, and no skills', () => {
  const skills = [{ name: 's1' }];
  const items = buildSlashMenuItems(FRONTEND_COMMANDS, skills, '', (k) => k);
  assert.deepEqual(items.map((i) => i.name), COMMON_COMMANDS);
  assert.ok(items.every((i) => i.kind === 'command' && i.title));
  // Everything else is a letter away, by name or by title.
  assert.ok(buildSlashMenuItems(FRONTEND_COMMANDS, skills, 's', (k) => k).some((i) => i.name === 's1'));
  assert.ok(buildSlashMenuItems(FRONTEND_COMMANDS, skills, 'whoami', (k) => k).some((i) => i.name === 'whoami'));
  assert.equal(buildSlashMenuItems(FRONTEND_COMMANDS, [], '压缩', key => messages.zh[key as keyof typeof messages.zh])[0].name, 'compact');
});

test('skills are sorted alphabetically by name (commands keep FRONTEND_COMMANDS order)', () => {
  const skills = [{ name: 'zebra', description: 'z' }, { name: 'apple', description: 'a' }];
  const items = buildSlashMenuItems(FRONTEND_COMMANDS, skills, 'e', (k) => k);
  const skillItems = items.filter((i) => i.kind === 'skill');
  assert.equal(skillItems[0].name, 'apple');
  assert.equal(skillItems[1].name, 'zebra');
});

test('/undo /remember /forget /memory dispatch to execServerCommand', async () => {
  const calls: string[] = [];
  const h: SlashHandlers = {
    setMode: () => {}, openModelPicker: () => {}, setProvider: () => {},
    changeDir: () => {}, openSessionSidebar: () => {}, reloadConfig: () => {},
    openSlashSkillsMenu: () => {}, notice: (t) => { calls.push(`notice:${t}`); },
    execServerCommand: (cmd, arg) => { calls.push(`exec:${cmd}:${arg}`); },
    t: (k) => k,
  };
  const map = buildCommandMap(FRONTEND_COMMANDS);
  await dispatchSlashCommand('/undo 2', map, h);
  await dispatchSlashCommand('/memory', map, h);
  await dispatchSlashCommand('/remember a fact', map, h);
  await dispatchSlashCommand('/forget stale', map, h);
  assert.deepEqual(calls, ['exec:undo:2', 'exec:memory:', 'exec:remember:a fact', 'exec:forget:stale']);
});

test('/context and /compact dispatch to execServerCommand', async () => {
  const calls: string[] = [];
  const h: SlashHandlers = {
    setMode: () => {}, openModelPicker: () => {}, setProvider: () => {}, changeDir: () => {},
    openSessionSidebar: () => {}, reloadConfig: () => {}, openSlashSkillsMenu: () => {},
    notice: () => {}, execServerCommand: (cmd, arg) => { calls.push(`exec:${cmd}:${arg}`); }, t: (k) => k,
  };
  const map = buildCommandMap(FRONTEND_COMMANDS);
  await dispatchSlashCommand('/context', map, h);
  await dispatchSlashCommand('/compact focus on the bug', map, h);
  assert.deepEqual(calls, ['exec:context:', 'exec:compact:focus on the bug']);
});

test('display commands dispatch to execServerCommand', async () => {
  const calls: string[] = [];
  const h: SlashHandlers = {
    setMode: () => {}, openModelPicker: () => {}, setProvider: () => {}, changeDir: () => {},
    openSessionSidebar: () => {}, reloadConfig: () => {}, openSlashSkillsMenu: () => {},
    notice: () => {}, execServerCommand: (cmd, arg) => { calls.push(`${cmd}:${arg}`); }, t: (k) => k,
  };
  const map = buildCommandMap(FRONTEND_COMMANDS);
  for (const c of ['whoami','status','config','diff','cost','todo']) await dispatchSlashCommand(`/${c}`, map, h);
  assert.deepEqual(calls, ['whoami:','status:','config:','diff:','cost:','todo:']);
});

test('/remember and /forget without arg emit a notice', async () => {
  const calls: string[] = [];
  const h: SlashHandlers = {
    setMode: () => {}, openModelPicker: () => {}, setProvider: () => {},
    changeDir: () => {}, openSessionSidebar: () => {}, reloadConfig: () => {},
    openSlashSkillsMenu: () => {}, notice: (t) => { calls.push(t); },
    execServerCommand: (cmd, arg) => { calls.push(`exec:${cmd}:${arg}`); },
    t: (k) => k,
  };
  const map = buildCommandMap(FRONTEND_COMMANDS);
  await dispatchSlashCommand('/remember', map, h);
  await dispatchSlashCommand('/forget', map, h);
  assert.deepEqual(calls, ['cmd.remember.needArg', 'cmd.forget.needArg']);
});

test('/review dispatches an explicit code_review scope through chat', async () => {
  const prompts: string[] = [];
  const h: SlashHandlers = {
    setMode: () => {}, openModelPicker: () => {}, setProvider: () => {},
    changeDir: () => {}, openSessionSidebar: () => {}, reloadConfig: () => {},
    openSlashSkillsMenu: () => {}, notice: () => {},
    submitPrompt: (text) => { prompts.push(text); },
    execServerCommand: () => {}, t: (k) => k,
  };
  const map = buildCommandMap(FRONTEND_COMMANDS);
  await dispatchSlashCommand('/review staged', map, h);
  assert.equal(prompts.length, 1);
  assert.match(prompts[0], /"scope":\{"kind":"staged"\}/);
});

test('/review range JSON-escapes the ref without duplicating it into prose', async () => {
  const prompts: string[] = [];
  const h: SlashHandlers = {
    setMode: () => {}, openModelPicker: () => {}, setProvider: () => {},
    changeDir: () => {}, openSessionSidebar: () => {}, reloadConfig: () => {},
    openSlashSkillsMenu: () => {}, notice: () => {},
    submitPrompt: (text) => { prompts.push(text); },
    execServerCommand: () => {}, t: (k) => k,
  };
  await dispatchSlashCommand('/review odd"ref', buildCommandMap(FRONTEND_COMMANDS), h);
  assert.match(prompts[0], /"base":"odd\\"ref"/);
  assert.doesNotMatch(prompts[0], /odd"ref\.\.HEAD/);
});

test('/skills query keeps completion in skills-only mode', async () => {
  const { detectSlashMenuQuery } = await import('./slashCommands.ts');
  const range = detectSlashMenuQuery('/skills atom');
  assert.deepEqual(range, { start: 0, query: 'atom', skillsOnly: true });
  const items = buildSlashMenuItems(FRONTEND_COMMANDS,
    [{ name: 'atomcode-smoke-test:atomcode-smoke-test', description: 'smoke' }],
    range!.query, key => key, range!.skillsOnly);
  assert.equal(items.length, 1);
  assert.equal(items[0].kind, 'skill');
  assert.equal('/skills atom'.slice(0, range!.start) + `/${items[0].name} `,
    '/atomcode-smoke-test:atomcode-smoke-test ');
});

test('plugin names beyond 30 characters remain completable, paths and arguments do not', async () => {
  const { detectSlashMenuQuery } = await import('./slashCommands.ts');
  const name = 'atomcode-smoke-test:atomcode-smoke-test';
  assert.equal(detectSlashMenuQuery(`/${name}`)?.query, name);
  assert.equal(detectSlashMenuQuery('/Users/theo/file'), null);
  assert.equal(detectSlashMenuQuery('/file.txt'), null);
  assert.equal(detectSlashMenuQuery('/review staged'), null);
  assert.equal(detectSlashMenuQuery('/skills atom\nother'), null);
  assert.deepEqual(detectSlashMenuQuery('hello /atom'), { start: 6, query: 'atom', skillsOnly: false });
});

test('/skills dispatch preserves its search argument', async () => {
  let query: string | undefined;
  const def = FRONTEND_COMMANDS.find(command => command.name === 'skills')!;
  await def.run('atom', { openSlashSkillsMenu: value => { query = value; } } as import('./slashCommands.ts').SlashHandlers);
  assert.equal(query, 'atom');
});

test('Chinese skill names parse, complete and dispatch without treating paths as commands', async () => {
  const name = '玲珑打包技能';
  const items = buildSlashMenuItems([], [{ name, description: '打包应用' }], '玲珑', (k) => k);
  assert.deepEqual(items.map((item) => item.name), [name]);
  assert.deepEqual(parseSlashCommand(`/${name} 应用`), { name, arg: '应用' });
  assert.deepEqual(parseSlashCommand(`/插件:${name}`), { name: `插件:${name}`, arg: '' });
  assert.equal(parseSlashCommand('/中文目录/文件'), null);
  assert.equal(parseSlashCommand('/玲珑\u200b打包'), null);
  const { h, calls } = fakeHandlers();
  const map = buildCommandMap([{ name, descKey: 'skill', run: (arg, handlers) => handlers.execServerCommand(name, arg) }]);
  assert.deepEqual(await dispatchSlashCommand(`/${name} 应用`, map, h), { handled: true });
  assert.deepEqual(calls, [`exec:${name}:应用`]);
});


test('display titles filter skills while completion and dispatch keep canonical IDs', async () => {
  const skills = [{ name: 'linyaps-packager', display_name: '玲珑打包技能', description: 'Build packages' }];
  const items = buildSlashMenuItems([], skills, '玲珑', (k) => k);
  assert.equal(items.length, 1);
  assert.equal(items[0].name, 'linyaps-packager');
  assert.equal(items[0].display_name, '玲珑打包技能');
  assert.equal(buildSlashMenuItems([], skills, 'linyaps', (k) => k).length, 1);
  const { h, calls } = fakeHandlers();
  const map = buildCommandMap([{ name: items[0].name, descKey: 'skill', run: (arg, handlers) => handlers.execServerCommand(items[0].name, arg) }]);
  assert.deepEqual(await dispatchSlashCommand(`/${items[0].name} app`, map, h), { handled: true });
  assert.deepEqual(calls, ['exec:linyaps-packager:app']);
  assert.deepEqual(await dispatchSlashCommand('/玲珑打包技能', map, h), { handled: false, unknown: true });
});

test('/quality dispatches to the server without changing approval mode', async () => {
  const { h, calls } = fakeHandlers();
  const result = await dispatchSlashCommand('/quality status', buildCommandMap(FRONTEND_COMMANDS), h);
  assert.deepEqual(result, { handled: true });
  assert.deepEqual(calls, ['exec:quality:status']);
});


test('/fork is in help and routes to the explicit server operation', async () => {
  const { h, calls } = fakeHandlers();
  assert(FRONTEND_COMMANDS.some(command => command.name === 'fork'));
  assert(buildHelpText(h.t).includes('/fork'));
  await dispatchSlashCommand('/fork', buildCommandMap(FRONTEND_COMMANDS), h);
  assert.deepEqual(calls, ['exec:fork:']);
});
