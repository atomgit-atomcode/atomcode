import { useEffect, useState } from 'preact/hooks';
import { hostQuestions } from '../lib/ask';
import { ConfirmDialog } from './ConfirmDialog';

type Shown = Parameters<Parameters<typeof hostQuestions>[0]>[0];

/** Where `ask()` appears. */
export function Questions() {
  const [question, setQuestion] = useState<Shown>(null);
  useEffect(() => hostQuestions(setQuestion), []);
  if (!question) return null;
  // Confirming answers first; the close that follows is then a no-op.
  return <div class="question-seat"><ConfirmDialog title={question.title} body={question.body} danger={false}
    confirmLabel={question.confirmLabel} cancelLabel={question.cancelLabel}
    onConfirm={() => question.answer(true)} onClose={() => question.answer(false)} /></div>;
}
