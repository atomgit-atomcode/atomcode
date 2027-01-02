import React, { useMemo, useState, useEffect, useRef } from 'react';
import { ChatMessage } from '../state/types';
import { useChatContext } from '../state/ChatProvider';
import { useT } from '../i18n';
import { highlightPlainText } from '../utils/search';
import { imageDataUrl } from '../utils/format';

interface UserMessageProps {
  message: ChatMessage;
  className?: string;
  searchQuery?: string;
  isCurrentMatch?: boolean;
}

export function UserMessage({ message, className = '', searchQuery, isCurrentMatch }: UserMessageProps) {
  const [expanded, setExpanded] = useState(false);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(message.text);
  const t = useT();
  const { state, dispatch, editQueuedMessage, removeQueuedMessage, steerQueuedMessage } = useChatContext();
  const saveDraft = () => {
    const next = draft.trim();
    if (!next) return;
    if (next !== message.text) editQueuedMessage(message.id, next);
    setEditing(false);
  };
  const textRef = useRef<HTMLDivElement>(null);
  const shouldCollapse = useMemo(() => {
    const lineCount = message.text.split('\n').length;
    return message.text.length > 1200 || lineCount > 18;
  }, [message.text]);

  // Auto-expand when this message is the current search match, so the
  // highlighted keyword is visible even in collapsed bubbles.
  useEffect(() => {
    if (isCurrentMatch && shouldCollapse) {
      setExpanded(true);
    }
  }, [isCurrentMatch, shouldCollapse]);

  // Scroll the active match into view. Deferred to the next frame so the
  // expand state has flushed to the DOM (overflow: hidden can otherwise
  // prevent the keyword from being scrolled into the visible area).
  useEffect(() => {
    if (!isCurrentMatch) return;
    const raf = requestAnimationFrame(() => {
      const el = textRef.current;
      if (!el) return;
      const mark = el.querySelector('mark.search-highlight');
      if (mark) {
        mark.scrollIntoView({ behavior: 'smooth', block: 'center' });
      } else {
        el.scrollIntoView({ behavior: 'smooth', block: 'center' });
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [isCurrentMatch, searchQuery, expanded]);

  const textHtml = useMemo(
    () => (searchQuery && searchQuery.trim() ? highlightPlainText(message.text, searchQuery) : undefined),
    [message.text, searchQuery],
  );

  return (
    <div className={`user-message-wrapper${message.queued ? ' is-queued' : ''}${className}${isCurrentMatch ? ' search-current' : ''}`}>
      <div className="user-message-bubble">
        {message.queued && (
          <div className="user-message-status">
            <span>{t(message.steering ? 'user.steering' : 'user.queued')}</span>
            {!message.steering && <span className="user-message-queued-actions">
              {/* A slash command is run by the next turn, not read by this one. */}
              {!editing && state.isGenerating && !state.recoveryLocked && !/^\/[\w:-]+(\s|$)/.test(message.text) && (
                <button
                  type="button"
                  className="user-message-queued-action"
                  title={t('user.queuedSteerTitle')}
                  onClick={() => steerQueuedMessage(message.id)}
                >
                  ↳ {t('user.queuedSteer')}
                </button>
              )}
              {!editing && (
                <button
                  type="button"
                  className="user-message-queued-action"
                  aria-label={t('user.queuedEdit')}
                  title={t('user.queuedEdit')}
                  onClick={() => {
                    setDraft(message.text);
                    setEditing(true);
                  }}
                >
                  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                    <path d="M17 3a2.828 2.828 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5L17 3z" />
                  </svg>
                </button>
              )}
              <button
                type="button"
                className="user-message-queued-action is-danger"
                aria-label={t('user.queuedDelete')}
                title={t('user.queuedDelete')}
                onClick={() => removeQueuedMessage(message.id)}
              >
                <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                  <line x1="18" y1="6" x2="6" y2="18" /><line x1="6" y1="6" x2="18" y2="18" />
                </svg>
              </button>
            </span>}
          </div>
        )}
        {editing && message.queued && !message.steering ? (
          <div className="user-message-queued-editor">
            <textarea
              className="user-message-queued-editor-input"
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault();
                  saveDraft();
                } else if (e.key === 'Escape') {
                  e.preventDefault();
                  setEditing(false);
                }
              }}
              autoFocus
            />
            <div className="user-message-queued-editor-bar">
              <button
                type="button"
                className="user-message-queued-editor-btn"
                disabled={!draft.trim()}
                onClick={saveDraft}
              >
                {t('user.queuedSave')}
              </button>
              <button
                type="button"
                className="user-message-queued-editor-btn"
                onClick={() => setEditing(false)}
              >
                {t('user.queuedCancel')}
              </button>
            </div>
          </div>
        ) : (
          <>
            {message.contextFiles && message.contextFiles.length > 0 && (
              <div className="user-message-attachments">
                {message.contextFiles.map((file) => (
                  <span key={file.path} className="user-message-attachment" title={file.path}>
                    <span className="user-message-attachment-icon">{file.type === 'selection' ? t('user.selection') : t('user.file')}</span>
                    <span className="user-message-attachment-name">{file.fileName}</span>
                  </span>
                ))}
              </div>
            )}
        {message.images && message.images.length > 0 && (
          <div className="user-message-images">
            {message.images.map((img, index) => (
              img.missing || !img.data ? (
                <div
                  key={`${img.media_type}-${index}`}
                  className="user-message-image-placeholder"
                  role="img"
                  aria-label={t('user.imageUnavailable')}
                  title={t('user.imageUnavailable')}
                >
                  <span aria-hidden="true" className="user-message-image-placeholder-icon">▧</span>
                  <span>{t('user.imageUnavailable')}</span>
                </div>
              ) : (
                <img
                  key={`${img.media_type}-${index}`}
                  className="user-message-image"
                  src={imageDataUrl(img)}
                  alt=""
                  onClick={() => {
                    // Only renderable images reach this branch, but the
                    // lightbox navigates by index over the full array —
                    // missing slots would otherwise abort the preview.
                    // Filter to renderable images and recompute the index
                    // so NEXT/PREV never land on a missing slot.
                    const renderable = (message.images ?? []).filter(
                      (i) => !i.missing && i.data,
                    );
                    const clicked = renderable.findIndex(
                      (i) => i.media_type === img.media_type && i.data === img.data,
                    );
                    if (clicked < 0) return;
                    dispatch({
                      type: 'OPEN_IMAGE_PREVIEW',
                      images: renderable,
                      index: clicked,
                    });
                  }}
                />
              )
            ))}
          </div>
        )}
        <div className={`user-message-text${shouldCollapse && !expanded ? ' is-collapsed' : ''}`}>
          <div ref={textRef} className="user-message-plain-text">
            {textHtml
              ? <span dangerouslySetInnerHTML={{ __html: textHtml }} />
              : message.text}
          </div>
        </div>
        {shouldCollapse && (
          <button
            type="button"
            className="user-message-toggle"
            onClick={() => setExpanded((value) => !value)}
          >
            {expanded ? t('user.collapse') : t('user.expand')}
          </button>
        )}
          </>
        )}
      </div>
    </div>
  );
}
