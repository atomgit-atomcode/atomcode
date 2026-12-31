import { marked } from 'marked';
import DOMPurify from 'dompurify';
import { useContext, useMemo } from 'preact/hooks';
import { localFilePath } from '../lib/fileLinks';
import { FileViewerContext } from '../lib/fileViewer';
import { createMathExtensions } from '../lib/markdownMath';
import { mathEngine, useMathReady } from '../lib/mathEngine';
import { splitMarkdown } from '../lib/markdownBlocks';
import { highlightCode } from '../lib/highlightCode';
import { copyToClipboard } from '../lib/clipboard';
import { showToast } from '../lib/toast';
import { useT } from '../settings';

marked.setOptions({ gfm: true, breaks: false });

// 关闭 GFM 单/双波浪号删除线：模型输出里 `~` 多是字面量（步骤区间 `1~3`、路径
// `~/projects`），而非删除线。开着的话 `步骤 1~3 …继续执行 4~7` 会被当成
// `1<del>3 …4</del>7`，吃掉波浪号且整段加删除线，与 TUI 显示不一致（issue #825）。
// 覆盖 del tokenizer 返回 undefined → 波浪号回退为普通文本。
marked.use({ tokenizer: { del: () => undefined } });

// 数学渲染：解析期分词（$...$、$$...$$、\(...\)、\[...\]），详见 lib/markdownMath.ts。
// 扩展先于内置 tokenizer 执行；它只消费数学起点，并跳过 HTML 原文区，
// 让代码 span/围栏由内置 tokenizer 消费（见 markdownMath.ts）。
marked.use({ extensions: createMathExtensions(mathEngine) });

// Custom code-block renderer → matches the ported .code-block-wrapper CSS.
const escapeHtml = (text: string) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');

const renderCode = (copyLabel: string) => function (code: string, infostring?: string) {
  const text = code ?? '';
  if (!text.trim()) return '';
  const lang = (infostring ?? '').split(/\s+/)[0] ?? '';
  const colored = highlightCode(text, lang)
    .map(({ kind, text }) => kind === 'plain' ? escapeHtml(text) : `<span class="hl-${kind}">${escapeHtml(text)}</span>`).join('');
  return (
    `<div class="code-block-wrapper">` +
    `<div class="code-block-banner"><span class="code-block-lang">${escapeHtml(lang)}</span>` +
    `<button class="copy-button" type="button">${escapeHtml(copyLabel)}</button></div>` +
    `<pre><code class="${lang ? `language-${escapeHtml(lang)}` : ''}">${colored}</code></pre>` +
    `</div>`
  );
};

function highlightHtml(html: string, search: string): string {
  if (!search.trim()) return html;
  const parser = new DOMParser();
  const doc = parser.parseFromString(html, 'text/html');
  const walk = doc.createTreeWalker(doc.body, NodeFilter.SHOW_TEXT, null);
  const nodes: Text[] = [];
  let node: Node | null;
  while ((node = walk.nextNode())) {
    nodes.push(node as Text);
  }
  const searchLower = search.toLowerCase();
  for (const textNode of nodes) {
    const text = textNode.nodeValue ?? '';
    if (!text.toLowerCase().includes(searchLower)) continue;
    
    const parent = textNode.parentNode;
    if (!parent) continue;

    // 数学子树不参与搜索高亮：往 KaTeX 的 MathML/排版 span 里插 <mark>
    // 会破坏渲染结构，且 annotation 里的 TeX 原文高亮无意义。
    if ((parent as HTMLElement).closest?.('.katex')) continue;

    const parentTag = (parent as HTMLElement).tagName?.toLowerCase();
    if (parentTag === 'script' || parentTag === 'style') continue;

    const newFragment = doc.createDocumentFragment();
    let lastIndex = 0;
    let index = text.toLowerCase().indexOf(searchLower);
    while (index !== -1) {
      if (index > lastIndex) {
        newFragment.appendChild(doc.createTextNode(text.substring(lastIndex, index)));
      }
      const mark = doc.createElement('mark');
      mark.className = 'msg-search-highlight';
      mark.textContent = text.substring(index, index + search.length);
      newFragment.appendChild(mark);
      lastIndex = index + search.length;
      index = text.toLowerCase().indexOf(searchLower, lastIndex);
    }
    if (lastIndex < text.length) {
      newFragment.appendChild(doc.createTextNode(text.substring(lastIndex)));
    }
    parent.replaceChild(newFragment, textNode);
  }
  return doc.body.innerHTML;
}

interface MarkdownProps { content: string; search?: string; sessionId?: string | null; documentPath?: string }

/** Long replies render in pieces, so text still arriving re-renders only the last one. */
export function Markdown({ content, ...rest }: MarkdownProps) {
  const pieces = useMemo(() => splitMarkdown(content ?? ''), [content]);
  const root = 'markdown-root assistant-message-content';
  if (pieces.length === 1) return <MarkdownPiece {...rest} content={pieces[0]} class={root} />;
  return <div class={root}>
    {pieces.map((piece, index) => <MarkdownPiece key={index} {...rest} content={piece} class="markdown-piece" />)}
  </div>;
}

function MarkdownPiece({ content, search, sessionId, documentPath, class: className }: MarkdownProps & { class: string }) {
  // Local links open in the owning session's workspace viewer. Without a
  // session or a viewer route they stay plain text: never browser navigation.
  const viewer = useContext(FileViewerContext);
  const linkable = Boolean(sessionId && viewer);
  const translate = useT();
  const copyLabel = translate('code.copy');
  const mathReady = useMathReady();
  const { html, files } = useMemo(() => {
    const files: string[] = [];
    const links = new marked.Renderer();
    const originalLink = links.link.bind(links);
    links.code = renderCode(copyLabel);
    links.link = (href, title, text) => {
      const path = localFilePath(href, documentPath);
      if (path === null) return originalLink(href, title, text);
      // Keep local destinations out of browser navigation without relaxing sanitization.
      if (!linkable) return `<span>${text}</span>`;
      const index = files.push(path) - 1;
      return originalLink('#', title, text).replace('<a ', `<a data-local-file="${index}" `);
    };
    const raw = marked.parse(content ?? '', { renderer: links }) as string;
    // SECURITY: model output is untrusted — sanitize before injecting as HTML.
    // KaTeX 输出携带 MathML <semantics><annotation encoding="..."> 原 TeX
    // （供无障碍/复制），DOMPurify 默认不放行这三个面，需显式 ADD。
    const clean = DOMPurify.sanitize(raw, {
      RETURN_DOM: true,
      ADD_ATTR: ['encoding'],
      ADD_TAGS: ['semantics', 'annotation', 'maction'],
    }) as HTMLElement;
    // A blocked URL must not leave a blue, non-functional anchor behind.
    clean.querySelectorAll('a:not([href])').forEach(link => link.replaceWith(...link.childNodes));
    const sanitized = clean.innerHTML;
    return { html: search?.trim() ? highlightHtml(sanitized, search) : sanitized, files };
  }, [content, search, linkable, documentPath, copyLabel, mathReady]);

  function onClick(e: MouseEvent) {
    const link = (e.target as HTMLElement)?.closest<HTMLAnchorElement>('a[data-local-file]');
    if (link) {
      e.preventDefault();
      const path = files[Number(link.dataset.localFile)];
      if (path !== undefined && sessionId) viewer?.open({ sessionId, path, view: 'content' });
      return;
    }
    const t = (e.target as HTMLElement)?.closest('.copy-button') as HTMLElement | null;
    // Read from the block itself: carrying a second, URL-encoded copy of every
    // snippet in an attribute made a streaming answer re-encode all of them.
    const code = t?.closest('.code-block-wrapper')?.querySelector('pre code')?.textContent;
    if (t && code != null) {
      void copyToClipboard(code).then(copied => {
        if (!copied) { showToast(translate('code.copyFailed'), 'error'); return; }
        t.textContent = translate('code.copied');
        setTimeout(() => { t.textContent = copyLabel; }, 1200);
      });
    }
  }

  return (
    <div
      class={className}
      onClick={onClick}
      onAuxClick={event => { if ((event.target as HTMLElement)?.closest('a[data-local-file]')) event.preventDefault(); }}
      dangerouslySetInnerHTML={{ __html: html }}
    />
  );
}
