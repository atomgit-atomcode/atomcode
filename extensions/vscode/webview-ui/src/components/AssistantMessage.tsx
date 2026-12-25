import React, { useState, useCallback, useRef, useEffect } from 'react';
import { ArtifactData, ChatMessage, MessageBlock, StatusData } from '../state/types';
import { Markdown } from './Markdown';
import { ToolCall } from './ToolCall';
import { PermissionRequest } from './PermissionRequest';
import { UserInputQuestion } from './UserInputQuestion';
import { ArtifactCodeView } from './ArtifactCodeView';
import { blocksFromLegacyMessage } from '../state/blocks';
import { filteredBlocks, groupTurnBlocks } from './turnGrouping';
import { classifyArtifactRenderKind, normalizeMarkdownArtifactContent, shouldRenderArtifactChrome } from './artifactRendering';
import { useT } from '../i18n';

interface AssistantMessageProps {
  message: ChatMessage;
  className?: string;
  searchQuery?: string;
  isCurrentMatch?: boolean;
}

function ArtifactBlock({ artifact }: { artifact: ArtifactData }) {
  const t = useT();
  const label = artifact.title || artifact.language || artifact.artifactType || t('assistant.artifact');
  const isStreaming = artifact.status === 'streaming';

  return (
    <div className={`artifact-block${isStreaming ? ' is-streaming' : ''}`}>
      <div className="artifact-header">
        <span className="artifact-title">{label}</span>
        {artifact.language && <span className="artifact-meta">{artifact.language}</span>}
        {isStreaming && <span className="artifact-status">{t('assistant.streaming')}</span>}
      </div>
      <ArtifactCodeView artifact={artifact} />
    </div>
  );
}

function StatusBlock({ status }: { status: StatusData }) {
  const t = useT();
  const message = status.kind === 'rate_limited'
    ? status.retryAfterSeconds !== undefined
      ? t('stream.rateLimitedRetrying', { seconds: status.retryAfterSeconds })
      : t('stream.rateLimitedPaused')
    : status.message;
  const attempt = status.kind === 'rate_limited' && status.attempt && status.maxAttempts
    ? `${status.attempt}/${status.maxAttempts}`
    : undefined;

  return (
    <div className={`assistant-status assistant-status-${status.kind}`}>
      <span className="assistant-status-message">{message}</span>
      {attempt && <span className="assistant-status-meta">{attempt}</span>}
    </div>
  );
}

/** One reasoning box: opens while it is thinking, folds once that thinking ends. */
function ReasoningBlock({ content, streaming, open, onToggle, searchQuery }: {
  content: string;
  streaming: boolean;
  open: boolean;
  onToggle: (open: boolean) => void;
  searchQuery?: string;
}) {
  const t = useT();
  // A search query forces it open so the indexed reasoning content is visible
  // where the highlight lands.
  return (
    <details className="reasoning-block" open={open || !!searchQuery}>
      <summary
        onClick={(event) => {
          // Own the toggle: native `<details>` toggles fire events for
          // programmatic open/close too, which would pin the box open.
          event.preventDefault();
          onToggle(!open);
        }}
      >
        <span className="reasoning-title">{t('assistant.reasoning')}</span>
        {streaming && <span className="reasoning-status">{t('assistant.reasoningStreaming')}</span>}
      </summary>
      <div className="reasoning-content">
        <Markdown content={content} streaming={streaming} searchQuery={searchQuery} />
      </div>
    </details>
  );
}

function blockCopyText(blocks: MessageBlock[]): string {
  const primary = blocks.map((block) => {
    if (block.type === 'text') return block.content;
    if (block.type === 'artifact') return block.artifact.content;
    if (block.type === 'status') return block.status.message;
    if (block.type === 'question') return block.request.question || block.request.header;
    return '';
  }).filter(Boolean).join('\n\n');
  if (primary) return primary;
  // Reasoning-only message: fall back to the thinking content itself.
  return blocks.map((block) => (block.type === 'reasoning' ? block.content : ''))
    .filter(Boolean).join('\n\n');
}

function AssistantBlock({ block, streaming, searchQuery }: { block: MessageBlock; streaming: boolean; searchQuery?: string }) {
  switch (block.type) {
    case 'text':
      return block.content ? <Markdown content={block.content} streaming={streaming} searchQuery={searchQuery} /> : null;
    case 'tool':
      return <ToolCall tool={block.tool} />;
    case 'reasoning':
      return null;
    case 'artifact':
      if (classifyArtifactRenderKind(block.artifact) === 'markdown') {
        return block.artifact.content
          ? <Markdown content={normalizeMarkdownArtifactContent(block.artifact.content)} streaming={block.artifact.status === 'streaming'} searchQuery={searchQuery} />
          : null;
      }
      return shouldRenderArtifactChrome(block.artifact)
        ? <ArtifactBlock artifact={block.artifact} />
        : <ArtifactCodeView artifact={block.artifact} />;
    case 'permission':
      if (block.request.status === 'expired') return <ExpiredPermission />;
      return block.request.status === 'pending' || block.request.status === 'submitting'
        ? <PermissionRequest request={block.request} />
        : null;
    case 'question':
      if (block.request.status === 'expired') return <ExpiredQuestion />;
      return block.request.status === 'pending' || block.request.status === 'submitting'
        ? <UserInputQuestion request={block.request} />
        : null;
    case 'status':
      return <StatusBlock status={block.status} />;
    default:
      return null;
  }
}

function ExpiredPermission() {
  const t = useT();
  return <span className="tool-name-secondary">{t('permission.expired')}</span>;
}

function ExpiredQuestion() {
  const t = useT();
  return <span className="tool-name-secondary">{t('userInput.expired')}</span>;
}

function getDotClass(isStreaming: boolean, hasError: boolean): string {
  if (isStreaming) return 'dot-brand dot-blink';
  if (hasError) return 'dot-error';
  return 'dot-success';
}

/** Streaming / standalone assistant message: renders every block in order, no folding. */
export function AssistantMessage({ message, className = '', searchQuery, isCurrentMatch }: AssistantMessageProps) {
  const t = useT();
  const contentRef = useRef<HTMLDivElement>(null);
  const allBlocks = message.blocks && message.blocks.length > 0 ? message.blocks : blocksFromLegacyMessage(message);
  const blocks = filteredBlocks(message);
  const hasError = blocks.some((block) =>
    block.type === 'tool' && (block.tool.status === 'error' || block.tool.status === 'incomplete'));
  const isStreaming = Boolean(message.streaming);
  const dotClass = getDotClass(isStreaming, hasError);
  const [copied, setCopied] = useState(false);
  const [reasoningExpanded, setReasoningExpanded] = useState<Record<string, boolean>>({});
  // Only a trailing reasoning block is the live "thinking" box. Reasoning
  // placed before its round's visible content must not steal focus/open.
  const activeBlockId = isStreaming
    && allBlocks.length > 0
    && allBlocks[allBlocks.length - 1].type === 'reasoning'
    ? allBlocks[allBlocks.length - 1].id
    : undefined;

  // Scroll the active match into view.
  useEffect(() => {
    if (!isCurrentMatch) return;
    const el = contentRef.current;
    if (!el) return;
    const mark = el.querySelector('mark.search-highlight');
    if (mark) {
      mark.scrollIntoView({ behavior: 'smooth', block: 'center' });
    } else {
      el.scrollIntoView({ behavior: 'smooth', block: 'center' });
    }
  }, [isCurrentMatch, searchQuery]);

  const handleCopy = useCallback(() => {
    const text = blockCopyText(blocks);
    navigator.clipboard.writeText(text).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    });
  }, [blocks]);

  const hasContent = blocks.length > 0;
  const onlyHiddenTodoBlocks = allBlocks.length > 0 && blocks.length === 0;

  if (onlyHiddenTodoBlocks) return null;

  return (
    <div className={`timeline-message ${dotClass}${className}${isCurrentMatch ? ' search-current' : ''}`}>
      <div className="assistant-message-content" ref={contentRef}>
        <div className="assistant-block-list">
          {blocks.map((block) => {
            if (block.type === 'reasoning') {
              if (!block.content) return null;
              const manual = reasoningExpanded[block.id];
              const isActive = isStreaming && block.id === activeBlockId;
              const open = manual !== undefined ? manual : isActive;
              return (
                <ReasoningBlock
                  key={block.id}
                  content={block.content}
                  streaming={isActive}
                  open={open}
                  onToggle={(value) => setReasoningExpanded((prev) => ({ ...prev, [block.id]: value }))}
                  searchQuery={searchQuery}
                />
              );
            }
            return <AssistantBlock key={block.id} block={block} streaming={isStreaming} searchQuery={searchQuery} />;
          })}
        </div>
        {isStreaming && !hasContent && <span className="streaming-cursor" />}
        {isStreaming && hasContent && <span className="streaming-cursor" />}
        {hasContent && !isStreaming && (
          <button className="msg-copy-btn" onClick={handleCopy}>
            {copied ? `✓ ${t('assistant.copied')}` : t('assistant.copy')}
          </button>
        )}
      </div>
    </div>
  );
}

/** All assistant messages of one completed Q&A turn, folded into one process + final answer. */
export function TurnAssistantGroup({
  messages,
  className = '',
  searchQuery,
  currentMatchMessageId,
  matchedMessageIds,
}: {
  messages: ChatMessage[];
  className?: string;
  searchQuery?: string;
  currentMatchMessageId?: string;
  matchedMessageIds?: Set<string>;
}) {
  const t = useT();
  const contentRef = useRef<HTMLDivElement>(null);
  const [copied, setCopied] = useState(false);
  const [expanded, setExpanded] = useState<boolean | undefined>(undefined);
  const [reasoningExpanded, setReasoningExpanded] = useState<Record<string, boolean>>({});

  const { processBlocks, answerItems, answerTextParts } = groupTurnBlocks(messages);

  const hasError = processBlocks.some(({ block }) =>
    block.type === 'tool' && (block.tool.status === 'error' || block.tool.status === 'incomplete'));
  const dotClass = getDotClass(false, hasError);
  const hasProcess = processBlocks.length > 0;
  const hasAnswer = answerItems.length > 0;

  const processMatched = processBlocks.some(({ messageId }) => matchedMessageIds?.has(messageId));
  const isCurrentMatch = Boolean(currentMatchMessageId)
    && messages.some((message) => message.id === currentMatchMessageId);
  const searchFor = (messageId: string) =>
    matchedMessageIds?.has(messageId) ? searchQuery : undefined;

  // Default: only the final answer stays visible; the whole processing is
  // folded. When there is no answer to show, keep the process open instead.
  const isOpen = expanded !== undefined ? expanded : !hasAnswer;
  const forceOpen = hasProcess && processMatched;

  useEffect(() => {
    if (!isCurrentMatch || !currentMatchMessageId) return;
    const el = contentRef.current;
    if (!el) return;
    // Scope the lookup to the message that actually owns the current match;
    // a grouped turn holds several messages, each with its own highlight marks.
    const scoped = Array.from(el.querySelectorAll<HTMLElement>('[data-message-id]'))
      .filter((node) => node.dataset.messageId === currentMatchMessageId);
    const anchor = scoped
      .map((node) => node.querySelector('mark.search-highlight') ?? node.firstElementChild)
      .find((candidate): candidate is Element => candidate !== null);
    (anchor ?? el).scrollIntoView({ behavior: 'smooth', block: 'center' });
  }, [isCurrentMatch, currentMatchMessageId, searchQuery, forceOpen]);

  const handleCopy = useCallback(() => {
    const text = answerTextParts.join('\n\n') || blockCopyText(answerItems.map((item) => item.block));
    navigator.clipboard.writeText(text).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    });
  }, [answerItems, answerTextParts]);

  if (!hasProcess && !hasAnswer) return null;

  const renderBlock = (block: MessageBlock, messageId: string) => {
    if (block.type === 'reasoning' && !block.content) return null;
    const isCurrentMessage = messageId === currentMatchMessageId;
    const content = block.type === 'reasoning'
      ? (
        <ReasoningBlock
          content={block.content}
          streaming={false}
          open={reasoningExpanded[block.id] ?? false}
          onToggle={(value) => setReasoningExpanded((prev) => ({ ...prev, [block.id]: value }))}
          searchQuery={searchFor(messageId)}
        />
      )
      : <AssistantBlock block={block} streaming={false} searchQuery={searchFor(messageId)} />;
    return (
      <div
        key={block.id}
        className={isCurrentMessage ? 'search-current' : undefined}
        data-message-id={messageId}
        style={{ display: 'contents' }}
      >
        {content}
      </div>
    );
  };

  return (
    <div className={`timeline-message ${dotClass}${className}`}>
      <div className="assistant-message-content" ref={contentRef}>
        <div className="assistant-block-list">
          {hasProcess && (
            <details className="turn-process" open={isOpen || forceOpen}>
              <summary
                onClick={(event) => {
                  event.preventDefault();
                  setExpanded(!(isOpen || forceOpen));
                }}
              >
                <span className="processing-title">{t('assistant.processing')}</span>
              </summary>
              <div className="turn-process-content">
                {processBlocks.map(({ block, messageId }) => renderBlock(block, messageId))}
              </div>
            </details>
          )}
          {answerItems.map(({ block, messageId }) => renderBlock(block, messageId))}
        </div>
        {answerTextParts.length > 0 && (
          <button className="msg-copy-btn" onClick={handleCopy}>
            {copied ? `✓ ${t('assistant.copied')}` : t('assistant.copy')}
          </button>
        )}
      </div>
    </div>
  );
}
