import React, { useRef, useEffect, useLayoutEffect, useCallback, useMemo } from 'react';
import { marked } from 'marked';
import DOMPurify from 'dompurify';
import { postMessage } from '../vscode';
import { escapeHtml, renderCodeBlockHtml } from './codeBlockRendering';
import { prepareMarkdownForRender } from './streamingMarkdown';
import { highlightHtml } from '../utils/search';
import { useT } from '../i18n';
import {
  openFileMessageFromVscodeUri,
  parseVscodeFileUri,
  renderVscodeFileAnchor,
  vscodeFileLinkExtension,
} from './vscodeFileLinks';

marked.setOptions({
  gfm: true,
  breaks: false,
});
marked.use({ extensions: [vscodeFileLinkExtension] });

interface MarkdownProps {
  content: string;
  streaming?: boolean;
  searchQuery?: string;
}

export function markdownToHtml(
  content: string,
  streaming = false,
  labels: { copy?: string; expandTable?: string; collapseTable?: string } = {},
): string {
  const renderer = new marked.Renderer();
  renderer.code = function (code: string, infostring?: string) {
    return renderCodeBlockHtml(code, infostring, labels);
  };
  renderer.html = function (html: string) {
    return escapeHtml(html);
  };
  let tableIndex = 0;
  const renderDefaultTable = renderer.table.bind(renderer);
  renderer.table = function (header: string, body: string) {
    const expandLabel = escapeHtml(labels.expandTable ?? 'Expand table columns');
    const collapseLabel = escapeHtml(labels.collapseTable ?? 'Collapse table columns');
    const table = renderDefaultTable(header, body);
    return `<div class="md-table-wrap"><button type="button" class="md-table-toggle" data-action="toggle-table"` +
      ` data-table-index="${tableIndex++}" aria-expanded="false"` +
      ` data-expand-label="${expandLabel}" data-collapse-label="${collapseLabel}"` +
      ` title="${expandLabel}" aria-label="${expandLabel}">` +
      `<span class="md-table-toggle-expand">${expandLabel}</span>` +
      `<span class="md-table-toggle-collapse">${collapseLabel}</span>` +
      `</button><div class="md-table-scroll">${table}</div></div>\n`;
  };
  const renderDefaultLink = renderer.link.bind(renderer);
  renderer.link = function (href: string, title: string | null | undefined, text: string) {
    return parseVscodeFileUri(href)
      ? renderVscodeFileAnchor(href, text)
      : renderDefaultLink(href, title, text);
  };
  const source = prepareMarkdownForRender(content, streaming);
  return marked.parse(source, { renderer }) as string;
}

function setTableExpanded(button: HTMLElement, expanded: boolean) {
  button.closest('.md-table-wrap')?.classList.toggle('is-expanded', expanded);
  const label = (expanded ? button.dataset.collapseLabel : button.dataset.expandLabel) ?? '';
  button.title = label;
  button.setAttribute('aria-label', label);
  button.setAttribute('aria-expanded', String(expanded));
}

export function Markdown({ content, streaming = false, searchQuery }: MarkdownProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  // Streaming appends rows and search inserts marks. Both replace the HTML,
  // but table order within this Markdown block remains stable.
  const expandedTables = useRef(new Set<string>());
  const t = useT();

  const handleActions = useCallback((e: MouseEvent) => {
    const target = e.target as HTMLElement;
    const fileLink = target.closest('a[data-vscode-file-uri]') as HTMLAnchorElement | null;
    if (fileLink) {
      e.preventDefault();
      const message = openFileMessageFromVscodeUri(fileLink.dataset.vscodeFileUri ?? '');
      if (message) postMessage(message);
      return;
    }
    const btn = target.closest('.copy-button') as HTMLElement | null;
    if (!btn) {
      const tableToggle = target.closest('.md-table-toggle') as HTMLElement | null;
      if (tableToggle) {
        const index = tableToggle.dataset.tableIndex;
        if (index === undefined) return;
        const expanded = !expandedTables.current.has(index);
        if (expanded) expandedTables.current.add(index);
        else expandedTables.current.delete(index);
        setTableExpanded(tableToggle, expanded);
      }
      return;
    }
    const wrapper = btn.closest('.code-block-wrapper') as HTMLElement | null;
    if (!wrapper) return;
    const codeEl = wrapper.querySelector('pre code');
    if (!codeEl) return;
    const code = wrapper.dataset.rawCode ?? codeEl.textContent ?? '';
    const action = btn.dataset.action;

    if (action === 'copy') {
      navigator.clipboard.writeText(code).then(() => {
        btn.title = t('tool.copied');
        setTimeout(() => { btn.title = t('assistant.copy'); }, 2000);
      });
    } else if (action === 'apply') {
      postMessage({ type: 'applyCode', code });
    } else if (action === 'insert') {
      postMessage({ type: 'insertCode', code });
    }
  }, []);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    el.addEventListener('click', handleActions);
    return () => el.removeEventListener('click', handleActions);
  }, [handleActions]);

  const html = useMemo(() => {
    const raw = markdownToHtml(content, streaming, {
      copy: t('assistant.copy'),
      expandTable: t('table.expand'),
      collapseTable: t('table.collapse'),
    });
    const highlighted = searchQuery && searchQuery.trim()
      ? highlightHtml(raw, searchQuery)
      : raw;
    return DOMPurify.sanitize(highlighted);
  }, [content, streaming, t, searchQuery]);

  useLayoutEffect(() => {
    if (!expandedTables.current.size) return;
    containerRef.current?.querySelectorAll<HTMLElement>('.md-table-toggle').forEach(button => {
      if (expandedTables.current.has(button.dataset.tableIndex ?? '')) setTableExpanded(button, true);
    });
  }, [html]);

  return (
    <div ref={containerRef} className="markdown-root" dangerouslySetInnerHTML={{ __html: html }} />
  );
}
