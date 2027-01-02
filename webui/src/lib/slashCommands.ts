export interface ParsedCommand {
  name: string;
  arg: string;
}

// 命令名支持 Unicode 字母和数字（包括中文技能名），保留 _-: 。
// 因为遇到空白即停，"/Users/me" 的 name 会含 '/' → 不匹配 → 判为非命令（路径回退聊天）。
const NAME_RE = /^[\p{L}\p{N}_:-]+$/u;

/** 解析一行输入为斜杠命令；非命令返回 null（调用方应作为普通聊天发送）。 */
export function parseSlashCommand(line: string): ParsedCommand | null {
  const trimmed = line.trim();
  if (!trimmed.startsWith('/')) return null;
  const body = trimmed.slice(1);
  const spaceIdx = body.search(/\s/);
  const name = spaceIdx === -1 ? body : body.slice(0, spaceIdx);
  if (!NAME_RE.test(name)) return null;
  const arg = spaceIdx === -1 ? '' : body.slice(spaceIdx + 1).trim();
  return { name, arg };
}

/** Composer completion range. /skills <query> explicitly filters only skills. */
export function detectSlashMenuQuery(text: string, cursor = text.length): { start: number; query: string; skillsOnly: boolean } | null {
  const before = text.slice(0, cursor);
  const browser = /^(\s*)\/skills[ \t]+([^\r\n]*)$/.exec(before);
  if (browser) return { start: browser[1].length, query: browser[2].trim(), skillsOnly: true };
  const slash = before.lastIndexOf('/');
  if (slash < 0 || (slash > 0 && !/\s/.test(before[slash - 1]))) return null;
  const query = before.slice(slash + 1);
  if (query.length > 256 || (query && !NAME_RE.test(query))) return null;
  return { start: slash, query, skillsOnly: false };
}

export type ApprovalMode = 'build' | 'plan' | 'bypass' | 'accept_edits';

/** Chat.tsx 注入的既有页面能力；命令 run() 只调用这些，不含自身业务逻辑。 */
export interface SlashHandlers {
  setMode(mode: ApprovalMode): void | Promise<void>;
  openModelPicker(): void;
  setProvider(name: string): void | Promise<void>;
  changeDir(path: string): void | Promise<void>;
  openSessionSidebar(): void;
  reloadConfig(): void | Promise<void>;
  openSlashSkillsMenu(query?: string): void;
  openPage?(page: 'skills' | 'mcp'): void;
  notice(text: string): void;
  submitPrompt?(text: string): void | Promise<void>;
  recap?(): void | Promise<void>;
  execServerCommand(command: string, arg: string): void | Promise<void>;
  t(key: string, params?: Record<string, string | number>): string;
}

export interface SlashCommandDef {
  name: string;
  aliases?: string[];
  /** i18n key，用于菜单描述与 /help。 */
  descKey: string;
  argHint?: string;
  /** Opens a page as soon as it is picked: there is nothing to add to it. */
  page?: 'skills' | 'mcp';
  run(arg: string, h: SlashHandlers): void | Promise<void>;
}

export const FRONTEND_COMMANDS: SlashCommandDef[] = [
  { name: 'plan', descKey: 'cmd.plan.desc', run: (_a, h) => h.setMode('plan') },
  { name: 'build', descKey: 'cmd.build.desc', run: (_a, h) => h.setMode('build') },
  {
    name: 'model',
    descKey: 'cmd.model.desc',
    argHint: '[name]',
    run: (a, h) => (a ? h.setProvider(a) : h.openModelPicker()),
  },
  {
    name: 'cd',
    descKey: 'cmd.cd.desc',
    argHint: '<path>',
    run: (a, h) => {
      if (!a) { h.notice(h.t('cmd.cd.needArg')); return; }
      return h.changeDir(a);
    },
  },
  { name: 'fork', descKey: 'cmd.fork.desc', run: (a, h) => h.execServerCommand('fork', a) },
  { name: 'resume', descKey: 'cmd.resume.desc', run: (_a, h) => h.openSessionSidebar() },
  { name: 'reload', descKey: 'cmd.reload.desc', run: (_a, h) => h.reloadConfig() },
  { name: 'skills', descKey: 'cmd.skills.desc', page: 'skills', run: (a, h) => (a || !h.openPage ? h.openSlashSkillsMenu(a) : h.openPage('skills')) },
  { name: 'mcp', descKey: 'cmd.mcp.desc', page: 'mcp', run: (_a, h) => h.openPage?.('mcp') },
  { name: 'help', descKey: 'cmd.help.desc', run: (_a, h) => h.notice(buildHelpText(h.t)) },
  {
    name: 'review',
    descKey: 'cmd.review.desc',
    argHint: '[staged|base]',
    run: (a, h) => h.submitPrompt?.(reviewPrompt(a)),
  },
  { name: 'undo', descKey: 'cmd.undo.desc', argHint: '[n]', run: (a, h) => h.execServerCommand('undo', a) },
  {
    name: 'remember',
    descKey: 'cmd.remember.desc',
    argHint: '<fact>',
    run: (a, h) => (a ? h.execServerCommand('remember', a) : h.notice(h.t('cmd.remember.needArg'))),
  },
  {
    name: 'forget',
    descKey: 'cmd.forget.desc',
    argHint: '<keyword>',
    run: (a, h) => (a ? h.execServerCommand('forget', a) : h.notice(h.t('cmd.forget.needArg'))),
  },
  { name: 'memory', descKey: 'cmd.memory.desc', run: (a, h) => h.execServerCommand('memory', a) },
  { name: 'hooks', descKey: 'hooks.title', run: (a, h) => h.execServerCommand('hooks', a) },
  { name: 'followup', descKey: 'cmd.followup.desc', run: (a, h) => h.execServerCommand('followup', a) },
  { name: 'goal', descKey: 'cmd.goal.desc', argHint: '<condition>', run: (a, h) => h.execServerCommand('goal', a) },
  { name: 'quality', descKey: 'cmd.quality.desc', argHint: 'on|off|status|evidence|waive <reason>', run: (a, h) => h.execServerCommand('quality', a) },
  { name: 'context', descKey: 'cmd.context.desc', run: (a, h) => h.execServerCommand('context', a) },
  { name: 'compact', descKey: 'cmd.compact.desc', argHint: '[focus]', run: (a, h) => h.execServerCommand('compact', a) },
  { name: 'recap', descKey: 'cmd.recap.desc', run: (_a, h) => h.recap?.() },
  { name: 'whoami', descKey: 'cmd.whoami.desc', run: (a, h) => h.execServerCommand('whoami', a) },
  { name: 'status', descKey: 'cmd.status.desc', run: (a, h) => h.execServerCommand('status', a) },
  { name: 'config', descKey: 'cmd.config.desc', run: (a, h) => h.execServerCommand('config', a) },
  { name: 'diff', descKey: 'cmd.diff.desc', run: (a, h) => h.execServerCommand('diff', a) },
  { name: 'cost', descKey: 'cmd.cost.desc', run: (a, h) => h.execServerCommand('cost', a) },
  { name: 'todo', descKey: 'cmd.todo.desc', run: (a, h) => h.execServerCommand('todo', a) },
];

/** What a bare `/` offers, most used first, each with a title of its own
 *  (`cmd.<name>.title`). The rest, and the skills, appear once something is typed. */
export const COMMON_COMMANDS = ['review', 'compact', 'plan', 'build', 'goal', 'diff', 'undo', 'fork', 'context', 'memory', 'skills', 'mcp'];

export function reviewPrompt(arg: string): string {
  const scope = arg.trim();
  if (!scope) {
    return 'Review my current uncommitted changes: call the `code_review` tool with ' +
      '{"scope":{"kind":"working_tree"}}, then give me a concise summary of its findings.';
  }
  if (scope.toLowerCase() === 'staged') {
    return 'Review my staged changes: call the `code_review` tool with ' +
      '{"scope":{"kind":"staged"}}, then give me a concise summary of its findings.';
  }
  return 'Review the requested committed range: call the `code_review` tool with ' +
    JSON.stringify({ scope: { kind: 'range', base: scope, head: 'HEAD' } }) +
    ', then give me a concise summary of its findings.';
}

export function buildCommandMap(defs: SlashCommandDef[]): Map<string, SlashCommandDef> {
  const m = new Map<string, SlashCommandDef>();
  for (const d of defs) {
    m.set(d.name, d);
    for (const a of d.aliases ?? []) m.set(a, d);
  }
  return m;
}

export function buildHelpText(t: (key: string, params?: Record<string, string | number>) => string): string {
  const lines = [t('cmd.help.title')];
  for (const d of FRONTEND_COMMANDS) {
    lines.push(`/${d.name}${d.argHint ? ' ' + d.argHint : ''} — ${t(d.descKey)}`);
  }
  return lines.join('\n');
}

export interface DispatchResult {
  handled: boolean;
  unknown?: boolean;
}

/** 解析并分发一行。非命令 → {handled:false}；未知命令 → {handled:false,unknown:true}（两者调用方都应作为普通聊天发送）。 */
export async function dispatchSlashCommand(
  line: string,
  map: Map<string, SlashCommandDef>,
  h: SlashHandlers,
): Promise<DispatchResult> {
  const parsed = parseSlashCommand(line);
  if (!parsed) return { handled: false };
  const def = map.get(parsed.name);
  if (!def) return { handled: false, unknown: true };
  await def.run(parsed.arg, h);
  return { handled: true };
}

export interface SlashMenuItem {
  name: string;
  description: string;
  kind: 'command' | 'skill';
  /** What a common command is called, next to its `/name`. */
  title?: string;
  page?: 'skills' | 'mcp';
  usage?: string;
  display_name?: string;
}

export function buildSlashMenuItems(
  commands: SlashCommandDef[],
  skills: { name: string; display_name?: string; description?: string }[],
  query: string,
  t: (key: string) => string,
  // `skillsOnly` renders a pure skills browser (the /skills command): commands are
  // dropped so the list is unambiguously skills. Uses the `kind` split rather than
  // a name prefix so plugin skills (their own namespace, not `skills:`) still show.
  skillsOnly = false,
  plugins: {name: string; description: string; usage?: string}[] = [],
): SlashMenuItem[] {
  const q = query.toLowerCase();
  const nameMatches: SlashMenuItem[] = [];
  const descriptionMatches: SlashMenuItem[] = [];
  function add(item: SlashMenuItem, names: string[]) {
    if (names.some((name) => name.toLowerCase().includes(q))) {
      nameMatches.push(item);
    } else if (item.description.toLowerCase().includes(q)) {
      descriptionMatches.push(item);
    }
  }
  if (!skillsOnly) {
    const rank = (command: SlashCommandDef) => (COMMON_COMMANDS.indexOf(command.name) + 1) || COMMON_COMMANDS.length + 1;
    for (const command of [...commands].sort((a, b) => rank(a) - rank(b))) {
      const title = COMMON_COMMANDS.includes(command.name) ? t(`cmd.${command.name}.title`) : undefined;
      if (!q && !title) continue;
      add({ name: command.name, title, page: command.page, description: t(command.descKey), kind: 'command' },
        [command.name, ...(title ? [title] : []), ...(command.aliases ?? [])]);
    }
  }
  if (!skillsOnly && plugins.length) {
    const reserved = new Set([...buildCommandMap(commands).keys(), ...skills.map(s => s.name)]);
    for (const plugin of plugins) {
      if (!reserved.has(plugin.name)) add({ ...plugin, kind: 'command' }, [plugin.name]);
    }
  }
  if (!q && !skillsOnly) return nameMatches;
  for (const skill of [...skills].sort((a, b) => a.name.localeCompare(b.name))) {
    add({ name: skill.name, display_name: skill.display_name, description: skill.description ?? '', kind: 'skill' },
      [skill.name, ...(skill.display_name ? [skill.display_name] : [])]);
  }
  return [...nameMatches, ...descriptionMatches];
}
