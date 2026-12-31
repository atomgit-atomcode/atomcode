import { useEffect, useState } from 'preact/hooks';
import { useT } from '../settings';
import { Notice } from './Notice';
import { dismissConfigProblem, subscribeConfigProblem, type ConfigProblem } from '../lib/configNotice';

/** A line across the top for what `config.toml` asks for and does not get. */
export function ConfigNotice() {
  const t = useT();
  const [problem, setProblem] = useState<ConfigProblem | null>(null);
  useEffect(() => subscribeConfigProblem(setProblem), []);
  if (!problem) return null;
  if (problem.kind === 'unreadable') {
    return <Notice tone="error" class="config-notice" onDismiss={dismissConfigProblem}>{problem.message}</Notice>;
  }
  return (
    <Notice tone="warning" class="config-notice" dismissLabel={t('compat.dismiss')} onDismiss={dismissConfigProblem}>
      {t('config.notInEffect')}
      <ul>{problem.lines.map(line => <li key={line}>{line}</li>)}</ul>
    </Notice>
  );
}
