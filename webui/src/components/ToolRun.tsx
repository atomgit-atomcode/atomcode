import type { VNode } from 'preact';
import { useState } from 'preact/hooks';
import { needsAttention, summarizeRun, toolKind, type ToolKind } from '../lib/toolRuns';
import type { ToolRow } from '../lib/toolRows';
import { useProcessDetail, useSettings } from '../settings';
import type { MsgKey } from '../i18n';
import { useDshBrowserCatalog } from './DshCardCatalog';
import { ToolTypeIcon } from './ToolIcon';
import { ChevronDown } from './icons';

/** What someone opened or folded by hand, by step: a row scrolled out of the
 *  mounted page and back must still be as they left it. */
const chosen = new Map<string, boolean>();

const ICON: Partial<Record<ToolKind, string>> = { edit: 'edit_file', run: 'bash' };

/** Consecutive steps as one line; the steps themselves are a click away. */
export function ToolRun({ tools, live, sessionId, row }: {
  tools: ToolRow[];
  /** In the turn still running, where the compact view leaves finished steps out. */
  live: boolean;
  sessionId: string | null;
  row: (tool: ToolRow) => VNode;
}) {
  const { t, lang } = useSettings();
  const detail = useProcessDetail();
  const catalog = useDshBrowserCatalog();
  const [, redraw] = useState(0);
  // A plugin's own card is content, not a step: folding would hide or restart it.
  const pinned = (tool: ToolRow) => needsAttention(tool)
    || Boolean(catalog && catalog.session === sessionId && catalog.tools.get(tool.name)?.length);
  if (live && detail === 'compact') return <>{tools.filter(tool => pinned(tool) || tool.status === 'error').map(row)}</>;
  if (tools.length < 2) return <>{tools.map(row)}</>;

  const open = tools.map(tool => chosen.get(tool.id)).find(choice => choice !== undefined) ?? detail === 'detailed';
  const { counts, failed } = summarizeRun(tools);
  const kinds = counts.map(({ kind }) => kind);
  const lead = kinds.find(kind => kind === 'edit') ?? kinds.find(kind => kind === 'run' && kinds.length === 1);
  const summary = counts.map(({ kind, count }) => t(`run.${kind}.${count === 1 ? 'one' : 'many'}` as MsgKey, { n: count }))
    .join(lang === 'zh' ? '，' : ', ');
  return <div class="tool-run">
    <button type="button" class="tool-run-toggle" aria-expanded={open} onClick={() => {
      for (const tool of tools) chosen.set(tool.id, !open);
      redraw(n => n + 1);
    }}>
      <ToolTypeIcon name={(lead && ICON[lead]) ?? tools.find(tool => toolKind(tool.name) === kinds[0])!.name} />
      <span class="tool-run-summary">{summary}</span>
      {failed > 0 && <span class="tool-annotation error">{t('run.failed', { n: failed })}</span>}
      <span class="tool-run-chevron"><ChevronDown /></span>
    </button>
    <div class={open ? 'tool-run-steps' : 'tool-run-now'}>{(open ? tools : tools.filter(pinned)).map(row)}</div>
  </div>;
}
