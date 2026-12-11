import React, { useState, useCallback, useRef, useEffect } from 'react';
import { ArtifactData, ChatMessage, MessageBlock, StatusData } from '../state/types';
import { Markdown } from './Markdown';
import { ToolCall } from './ToolCall';
import { PermissionRequest } from './PermissionRequest';
import { UserInputQuestion } from './UserInputQuestion';
import { ArtifactCodeView } from './ArtifactCodeView';
import { blocksFromLegacyMessage } from '../state/blocks';
import { shouldRenderToolCall } from '../state/todo';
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

function ReasoningBlock({ content, streaming, open, searchQuery }: { content: string; streaming: boolean; open: boolean; searchQuery?: string }) {
  const t = useT();
  // Expanded while the reasoning stream is arriving; once a later block
  // (text/tool) takes over the stream tail, it collapses back to a summary.
  // A search query forces it open: the content is indexed for search, so a
  // collapsed block would swallow the match and land the hit on a message
  // that shows no highlight.
  return (
    <details className="reasoning-block" open={open || !!searchQuery}>
      <summary>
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

function AssistantBlock({ block, streaming, active, searchQuery }: { block: MessageBlock; streaming: boolean; active: boolean; searchQuery?: string }) {
  switch (block.type) {
    case 'text':
      return block.content ? <Markdown content={block.content} streaming={streaming} searchQuery={searchQuery} /> : null;
    case 'tool':
      return <ToolCall tool={block.tool} />;
    case 'reasoning':
      // Only the tail reasoning block is still streaming; earlier ones have
      // already been taken over by a later text/tool block and stay collapsed.
      return block.content ? <ReasoningBlock content={block.content} streaming={streaming && active} open={active} searchQuery={searchQuery} /> : null;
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

export function AssistantMessage({ message, className = '', searchQuery, isCurrentMatch }: AssistantMessageProps) {
  const t = useT();
  const contentRef = useRef<HTMLDivElement>(null);
  const allBlocks = message.blocks && message.blocks.length > 0 ? message.blocks : blocksFromLegacyMessage(message);
  const blocks = allBlocks.filter((block) => block.type !== 'tool' || shouldRenderToolCall(block.tool));
  const hasError = blocks.some((block) =>
    block.type === 'tool' && (block.tool.status === 'error' || block.tool.status === 'incomplete'));
  const isStreaming = Boolean(message.streaming);
  const dotClass = getDotClass(isStreaming, hasError);
  const [copied, setCopied] = useState(false);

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

  // Judge the stream tail against the unfiltered block list: trailing blocks
  // hidden from rendering (e.g. tool calls filtered out) must not make an
  // earlier reasoning block look like it is still streaming.
  const activeBlockId = isStreaming && allBlocks.length > 0
    ? allBlocks[allBlocks.length - 1].id
    : undefined;

  return (
    <div className={`timeline-message ${dotClass}${className}${isCurrentMatch ? ' search-current' : ''}`}>
      <div className="assistant-message-content" ref={contentRef}>
        <div className="assistant-block-list">
          {blocks.map((block) => (
            <AssistantBlock
              key={block.id}
              block={block}
              streaming={isStreaming}
              active={block.id === activeBlockId}
              searchQuery={searchQuery}
            />
          ))}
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
