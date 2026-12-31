import type { VNode } from 'preact';
import { useState } from 'preact/hooks';
import { createRunChoices, summarizeRun, toolKind, type ToolKind } from '../lib/toolRuns';
import type { ToolRow } from '../lib/toolRows';
import { useSettings } from '../settings';
import type { MsgKey } from '../i18n';
import { ToolTypeIcon } from './ToolIcon';
import { ChevronDown } from './icons';

/** What someone opened or folded by hand, by step: a row scrolled out of the
 *  mounted page and back must still be as they left it. */
const chosen = createRunChoices();

const ICON: Partial<Record<ToolKind, string>> = { edit: 'edit_file', run: 'bash' };

/** Consecutive steps as one line; the steps themselves are a click away. */
export function ToolRun({ tools, bare, pinned, sessionId, turnKey, row }: {
  tools: ToolRow[];
  /** The steps are behind the turn's row: only the ones that must be seen are
   *  given, with no summary. */
  bare: boolean;
  pinned: (tool: ToolRow) => boolean;
  sessionId: string | null;
  turnKey: string;
  row: (tool: ToolRow) => VNode;
}) {
  const { t, lang, processDetail } = useSettings();
  const [, redraw] = useState(0);
  if (bare || tools.length < 2) return <>{tools.map(row)}</>;

  const open = chosen.get(sessionId, turnKey, tools) ?? processDetail === 'detailed';
  const { counts, failed } = summarizeRun(tools);
  const kinds = counts.map(({ kind }) => kind);
  const lead = kinds.find(kind => kind === 'edit') ?? kinds.find(kind => kind === 'run' && kinds.length === 1);
  const summary = counts.map(({ kind, count }) => t(`run.${kind}.${count === 1 ? 'one' : 'many'}` as MsgKey, { n: count }))
    .join(lang === 'zh' ? '，' : ', ');
  return <div class="tool-run">
    <button type="button" class="tool-run-toggle" aria-expanded={open} onClick={() => {
      chosen.set(sessionId, turnKey, tools, !open);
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
