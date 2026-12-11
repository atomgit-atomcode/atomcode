import React, { useCallback, useState } from 'react';
import { UserInputQuestionData } from '../state/types';
import { useChatContext } from '../state/ChatProvider';
import { postMessage } from '../vscode';
import { useT } from '../i18n';

interface UserInputQuestionProps {
  request: UserInputQuestionData;
}

export function UserInputQuestion({ request }: UserInputQuestionProps) {
  const { dispatch } = useChatContext();
  const t = useT();
  const [selected, setSelected] = useState<number[]>([]);
  const [text, setText] = useState('');
  // Batch form (request.questions): per-sub-question answer state.
  // Selection is tracked by OPTION INDEX (labels may repeat; the label list is
  // only resolved at submit time, so the wire format stays label-based).
  const [batch, setBatch] = useState<Array<{ selected: number[]; text: string }>>([]);

  const mode = request.mode ?? (request.options?.length ? 'single' : 'text');
  const batchQuestions = request.questions ?? [];
  const submitting = request.status === 'submitting';

  const respond = useCallback((declined: boolean, sel: string[], freeText: string | null) => {
    // Optimistically flip to 'submitting' (like the permission card) so the
    // controls lock; USER_INPUT_RESULT settles it to answered or back to pending.
    dispatch({ type: 'USER_INPUT_RESOLVED', requestId: request.requestId, status: 'submitting' });
    postMessage({
      type: 'userInputResponse',
      sessionId: request.sessionId,
      requestId: request.requestId,
      declined,
      selected: sel,
      text: freeText,
    });
  }, [request.requestId, request.sessionId, dispatch]);

  const respondBatch = useCallback((declined: boolean) => {
    dispatch({ type: 'USER_INPUT_RESOLVED', requestId: request.requestId, status: 'submitting' });
    postMessage({
      type: 'userInputResponse',
      sessionId: request.sessionId,
      requestId: request.requestId,
      declined,
      responses: batchQuestions.map((sub, i) => {
        const labels = (sub.options ?? []).map((o) => o.label);
        return {
          declined,
          selected: declined ? [] : (batch[i]?.selected ?? []).filter((idx) => idx < labels.length).map((idx) => labels[idx]),
          text: declined ? null : batch[i]?.text || null,
        };
      }),
    });
  }, [request.requestId, request.sessionId, batchQuestions, batch, dispatch]);

  const toggleBatchOption = useCallback((qi: number, oi: number, multiple: boolean) => {
    setBatch((prev) => {
      const next = prev.slice();
      while (next.length <= qi) next.push({ selected: [], text: '' });
      const cur = next[qi].selected;
      next[qi] = {
        ...next[qi],
        selected: multiple
          ? (cur.includes(oi) ? cur.filter((i) => i !== oi) : [...cur, oi])
          : (cur.includes(oi) ? [] : [oi]),
      };
      return next;
    });
  }, []);

  const setBatchText = useCallback((qi: number, value: string) => {
    setBatch((prev) => {
      const next = prev.slice();
      while (next.length <= qi) next.push({ selected: [], text: '' });
      next[qi] = { ...next[qi], text: value };
      return next;
    });
  }, []);

  const toggleOption = useCallback((oi: number) => {
    setSelected((prev) => (prev.includes(oi) ? prev.filter((i) => i !== oi) : [...prev, oi]));
  }, []);

  if (submitting) {
    return (
      <div className="user-input-block">
        <div className="user-input-header">{request.header || t('userInput.defaultTitle')}</div>
        <div className="user-input-status">{t('userInput.submitting')}</div>
      </div>
    );
  }

  if (batchQuestions.length) {
    return (
      <div className="user-input-block">
        {request.header && <div className="user-input-header">{request.header}</div>}
        {request.error !== undefined && (
          <div className="user-input-error">{request.error || t('userInput.notAccepted')}</div>
        )}
        {batchQuestions.map((sub, qi) => {
          const subMode = sub.mode ?? (sub.options?.length ? 'single' : 'text');
          return (
            <div key={qi} className="user-input-batch-item">
              {sub.header && <div className="user-input-header">{sub.header}</div>}
              {sub.question && <div className="user-input-question">{sub.question}</div>}
              {sub.options?.length ? (
                <div className="user-input-options">
                  {sub.options.map((option, oi) => {
                    const active = batch[qi]?.selected.includes(oi) ?? false;
                    return (
                      <button
                        key={`${qi}-${oi}-${option.label}`}
                        className={active ? 'user-input-option active' : 'user-input-option'}
                        onClick={() => toggleBatchOption(qi, oi, subMode === 'multiple')}
                        title={option.description}
                      >
                        {subMode === 'multiple' && <span className="user-input-check">{active ? '☑' : '☐'}</span>}
                        <span>{option.label}</span>
                        {option.description && <span className="user-input-option-desc">{option.description}</span>}
                      </button>
                    );
                  })}
                </div>
              ) : null}
              {subMode === 'text' && (
                <textarea
                  className="user-input-text"
                  rows={2}
                  placeholder={t('userInput.textPlaceholder')}
                  value={batch[qi]?.text ?? ''}
                  onChange={(e) => setBatchText(qi, e.target.value)}
                />
              )}
            </div>
          );
        })}
        <div className="user-input-actions">
          <button
            className="user-input-submit"
            disabled={batchQuestions.every((_, i) => !(batch[i]?.selected.length) && !(batch[i]?.text.trim()))}
            onClick={() => respondBatch(false)}
          >
            {t('userInput.submit')}
          </button>
          <button className="user-input-decline" onClick={() => respondBatch(true)}>
            {t('userInput.decline')}
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="user-input-block">
      {request.header && <div className="user-input-header">{request.header}</div>}
      {request.question && <div className="user-input-question">{request.question}</div>}
      {request.error !== undefined && (
        <div className="user-input-error">{request.error || t('userInput.notAccepted')}</div>
      )}
      {request.options?.length ? (
        <div className="user-input-options">
          {request.options.map((option, oi) => {
            const active = selected.includes(oi);
            return (
              <button
                key={`${oi}-${option.label}`}
                className={active ? 'user-input-option active' : 'user-input-option'}
                onClick={() => (mode === 'single' ? respond(false, [option.label], text || null) : toggleOption(oi))}
                title={option.description}
              >
                {mode === 'multiple' && <span className="user-input-check">{active ? '☑' : '☐'}</span>}
                <span>{option.label}</span>
                {option.description && <span className="user-input-option-desc">{option.description}</span>}
              </button>
            );
          })}
        </div>
      ) : null}
      {mode === 'multiple' && (
        <div className="user-input-actions">
          <button
            className="user-input-submit"
            disabled={selected.length === 0 && !text.trim()}
            onClick={() => respond(
              false,
              selected.filter((idx) => idx < (request.options?.length ?? 0)).map((idx) => request.options![idx].label),
              text || null,
            )}
          >
            {t('userInput.submit')}
          </button>
        </div>
      )}
      {/* `custom` is normalized to true on the daemon; only an explicit false
          (legacy wire data) suppresses the free-form escape hatch. */}
      {request.custom !== false && (
        <textarea
          className="user-input-text"
          rows={2}
          placeholder={t('userInput.textPlaceholder')}
          value={text}
          onChange={(e) => setText(e.target.value)}
        />
      )}
      {(mode === 'text' || mode === 'single') && (
        <div className="user-input-actions">
          <button
            className="user-input-submit"
            disabled={!text.trim() && selected.length === 0}
            onClick={() => respond(
              false,
              // `mode: 'text'` can still carry options (older wire data); a
              // click there only toggles selection, so the submit must not
              // silently drop what the user picked.
              selected.filter((idx) => idx < (request.options?.length ?? 0)).map((idx) => request.options![idx].label),
              text,
            )}
          >
            {t('userInput.submit')}
          </button>
        </div>
      )}
      <div className="user-input-actions">
        <button className="user-input-decline" onClick={() => respond(true, [], null)}>
          {t('userInput.decline')}
        </button>
      </div>
    </div>
  );
}
