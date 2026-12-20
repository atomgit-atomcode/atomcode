import React, { useRef, useEffect, useCallback, useState, useMemo } from 'react';
import { useChatContext } from '../state/ChatProvider';
import { UserMessage } from './UserMessage';
import { AssistantMessage, TurnAssistantGroup } from './AssistantMessage';
import { SearchBar } from './SearchBar';
import { useT } from '../i18n';
import { highlightPlainText } from '../utils/search';

export function MessageList() {
  const { state } = useChatContext();
  const t = useT();
  const bottomRef = useRef<HTMLDivElement>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const [isUserScrolledUp, setIsUserScrolledUp] = useState(false);
  const followingRef = useRef(true);
  const lastScrollTop = useRef(0);

  const setFollowing = useCallback((following: boolean) => {
    followingRef.current = following;
    setIsUserScrolledUp(!following);
  }, []);

  const scrollToBottom = useCallback(() => {
    bottomRef.current?.scrollIntoView({ behavior: 'smooth' });
    setFollowing(true);
  }, [setFollowing]);

  // Upward movement releases follow immediately. Proximity alone never resumes it.
  const handleScroll = useCallback(() => {
    const el = containerRef.current;
    if (!el) return;
    if (el.scrollHeight - el.scrollTop - el.clientHeight <= 2) setFollowing(true);
    else if (el.scrollTop < lastScrollTop.current - 0.5) setFollowing(false);
    lastScrollTop.current = el.scrollTop;
  }, [setFollowing]);

  // Only auto-scroll if the user hasn't scrolled up
  // Use instant scroll to avoid layout repaint flicker during frequent
  // tool-result updates (bash commands with long output). Smooth scroll
  // is reserved for the manual scroll-to-bottom button click.
  useEffect(() => {
    if (followingRef.current) {
      bottomRef.current?.scrollIntoView();
      lastScrollTop.current = containerRef.current?.scrollTop ?? 0;
    }
  }, [state.messages, state.queuedMessages, state.isGenerating]);

  const query = state.searchQuery;
  const hasSearch = query.trim().length > 0;
  const lastMessageId = state.messages[state.messages.length - 1]?.id;

  // Build a set of message ids that contain matches, plus the id of the
  // message that holds the currently focused match.
  const matchedIds = useMemo(() => {
    if (!hasSearch) return new Set<string>();
    return new Set(state.search.matches.map((m) => m.messageId));
  }, [hasSearch, state.search.matches]);

  const currentMatchMessageId = useMemo(() => {
    if (!hasSearch || state.search.matches.length === 0) return undefined;
    return state.search.matches[state.search.currentMatchIndex]?.messageId;
  }, [hasSearch, state.search]);

  return (
    <>
      <SearchBar />
      <div
        ref={containerRef}
        className={`messages-container${hasSearch ? ' dimmed' : ''}`}
        onScroll={handleScroll}
      >
        {(() => {
          type DisplayTurn = { key: string; user?: typeof state.messages[number]; assistants: typeof state.messages; errors: typeof state.messages };
          type DisplayItem = { kind: 'turn'; turn: DisplayTurn } | { kind: 'message'; message: typeof state.messages[number] };
          const items: DisplayItem[] = [];
          let currentTurn: DisplayTurn | null = null;
          for (const msg of state.messages) {
            if (msg.role === 'user') {
              currentTurn = { key: `turn-${msg.id}`, user: msg, assistants: [], errors: [] };
              items.push({ kind: 'turn', turn: currentTurn });
            } else if (msg.role === 'assistant') {
              if (!currentTurn) {
                currentTurn = { key: `turn-${msg.id}`, assistants: [], errors: [] };
                items.push({ kind: 'turn', turn: currentTurn });
              }
              currentTurn.assistants.push(msg);
            } else if (currentTurn) {
              currentTurn.errors.push(msg);
            } else {
              items.push({ kind: 'message', message: msg });
            }
          }

          const decorate = (msg: typeof state.messages[number]) => {
            const isMatch = hasSearch && matchedIds.has(msg.id);
            const isCurrentMatch = msg.id === currentMatchMessageId;
            const highlightClass = `${isMatch ? ' highlighted' : ''}${msg.id === lastMessageId ? ' is-last' : ''}`;
            return { isMatch, isCurrentMatch, highlightClass };
          };

          const renderError = (msg: typeof state.messages[number]) => {
            const { isCurrentMatch, highlightClass } = decorate(msg);
            return (
              <div key={msg.id} className={`timeline-message dot-error${highlightClass}${isCurrentMatch ? ' search-current' : ''}`}>
                <div className="error-message-content">
                  {hasSearch
                    ? <span dangerouslySetInnerHTML={{ __html: highlightPlainText(msg.text ?? '', query) }} />
                    : msg.text}
                </div>
              </div>
            );
          };

          return items.map((item) => {
            if (item.kind === 'message') return renderError(item.message);
            const { turn } = item;
            const streamingTurn = turn.assistants.some((msg) => msg.streaming);
            const isLastTurn = turn.assistants[turn.assistants.length - 1]?.id === lastMessageId
              || turn.user?.id === lastMessageId;
            return (
              <React.Fragment key={turn.key}>
                {turn.user && (() => {
                  const msg = turn.user;
                  const { isCurrentMatch, highlightClass } = decorate(msg);
                  return (
                    <UserMessage
                      message={msg}
                      className={highlightClass}
                      searchQuery={hasSearch ? query : undefined}
                      isCurrentMatch={isCurrentMatch}
                    />
                  );
                })()}
                {turn.assistants.length > 0 && (streamingTurn ? (
                  turn.assistants.map((msg) => {
                    const { isCurrentMatch, highlightClass } = decorate(msg);
                    return (
                      <AssistantMessage
                        key={msg.id}
                        message={msg}
                        className={highlightClass}
                        searchQuery={hasSearch ? query : undefined}
                        isCurrentMatch={isCurrentMatch}
                      />
                    );
                  })
                ) : (
                  <TurnAssistantGroup
                    messages={turn.assistants}
                    className={`${turn.assistants.some((msg) => decorate(msg).isMatch) ? ' highlighted' : ''}${isLastTurn ? ' is-last' : ''}`}
                    searchQuery={hasSearch ? query : undefined}
                    currentMatchMessageId={currentMatchMessageId}
                    matchedMessageIds={hasSearch ? matchedIds : undefined}
                  />
                ))}
                {turn.errors.map(renderError)}
              </React.Fragment>
            );
          });
        })()}
        {state.queuedMessages.map((msg) => {
          const isMatch = hasSearch && matchedIds.has(msg.id);
          const highlightClass = isMatch ? ' highlighted' : '';
          return (
            <UserMessage
              key={msg.id}
              message={msg}
              className={highlightClass}
              searchQuery={hasSearch ? query : undefined}
              isCurrentMatch={false}
            />
          );
        })}
        <div ref={bottomRef} />
        {isUserScrolledUp && (
          <button
            className="scroll-to-bottom-btn"
            onClick={scrollToBottom}
            aria-label={t('search.scrollLatest')}
            title={t('search.scrollLatest')}
          >
            <svg width="16" height="16" viewBox="0 0 16 16" fill="none">
              <path d="M4 6L8 10L12 6" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          </button>
        )}
      </div>
      <div className="message-gradient" />
    </>
  );
}
