import { useEffect, useRef, useState } from "preact/hooks";
import { RelayRejectedError, searchFiles, workbenchRequest, type FsSearchMatch } from "../api";
import { searchToken } from "../lib/fileSearch";
import { ChevronDown, ChevronRight, CloseIcon, FileIcon, FolderIcon, SearchIcon } from "./icons";

type Entry = { name: string; directory: boolean };
type Folder = {
  session: string;
  /** Listings already seen, so reopening a folder shows its rows at once. */
  seen: Map<string, Entry[]>;
  open: string[];
  /** Fetch only while the panel is on screen; `version` asks for a refresh. */
  active: boolean;
  version: number;
  zh: boolean;
  onToggle: (path: string) => void;
  onOpenFile: (path: string) => void;
  onRetry: () => void;
};
const INDENT = 16;

/** The rows of one folder and, below each open one, the rows of that. */
function FolderRows({ path, depth, ...folder }: Folder & { path: string; depth: number }) {
  const { session, seen, open, active, version, zh } = folder;
  const [entries, setEntries] = useState(() => seen.get(path));
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    // The current rows stay while this loads: a refresh must not flash the
    // tree or lose its scroll and focus.
    workbenchRequest<Entry[]>("files?" + new URLSearchParams({ session_id: session, path }))
      .then((data) => {
        if (cancelled) return;
        setError(null);
        setEntries((old) => {
          const same = old?.length === data.length && old.every((entry, i) =>
            entry.name === data[i].name && entry.directory === data[i].directory);
          const next = same ? old! : data;
          seen.set(path, next);
          return next;
        });
      })
      .catch((e) => {
        if (!cancelled) setError(e instanceof RelayRejectedError ? "" : String(e));
      });
    return () => { cancelled = true; };
  }, [session, path, version, active]);
  const inset = { paddingLeft: 8 + depth * INDENT };
  return (
    <>
      {error && depth === 0 && <p role="alert" class="workbench-error">{error}</p>}
      {!entries && error === null && <p role="status" style={inset}>{zh ? "正在加载目录…" : "Loading directory…"}</p>}
      {error !== null && <p role="status" style={inset} title={error || undefined}>
        {entries
          ? (zh ? "刷新失败，显示上次的目录。" : "Refresh failed. Showing the last directory listing.")
          : (zh ? "目录加载失败。" : "Directory could not be loaded.")}
        <button onClick={folder.onRetry}>{zh ? "重试" : "Retry"}</button>
      </p>}
      {entries?.length === 0 && error === null && <p role="status" style={inset}>{zh ? "空目录" : "Empty directory"}</p>}
      {entries?.map((entry) => {
        const child = path ? path + "/" + entry.name : entry.name;
        const expanded = entry.directory && open.includes(child);
        return [
          <button
            key={entry.name}
            style={inset}
            aria-expanded={entry.directory ? expanded : undefined}
            onClick={() => entry.directory ? folder.onToggle(child) : folder.onOpenFile(child)}
          >
            <span class="workbench-tree-arrow" aria-hidden="true">
              {entry.directory && (expanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />)}
            </span>
            {entry.directory ? <FolderIcon size={14} /> : <FileIcon size={14} />}
            <span class="workbench-tree-name">{entry.name}</span>
          </button>,
          expanded && <FolderRows key={entry.name + "/"} {...folder} path={child} depth={depth + 1} />,
        ];
      })}
    </>
  );
}

/** The workspace's files as a tree, with a search by name above it. */
export function WorkbenchFiles({ cwd, hidden, onReveal, ...folder }: Omit<Folder, "seen"> & {
  cwd: string;
  /** An open file covers the list, which keeps its rows and place behind it. */
  hidden: boolean;
  /** Open this folder and those above it. */
  onReveal: (path: string) => void;
}) {
  const { zh } = folder;
  const seen = useRef(new Map<string, Entry[]>());
  const [query, setQuery] = useState("");
  const [found, setFound] = useState<{ token: string; matches: FsSearchMatch[]; more?: boolean; error?: string } | null>(null);
  const token = searchToken(query, cwd);
  useEffect(() => {
    if (!token || !cwd) { setFound(null); return; }
    const controller = new AbortController();
    const timer = setTimeout(() => {
      searchFiles(cwd, token, controller.signal, true)
        .then((result) => {
          if (!controller.signal.aborted)
            setFound({ token, matches: result.matches ?? [], more: result.more, error: result.error });
        })
        .catch((e) => {
          if (!controller.signal.aborted) setFound({ token, matches: [], error: String(e) });
        });
    }, 150);
    return () => { clearTimeout(timer); controller.abort(); };
  }, [token, cwd]);
  const choose = (match: FsSearchMatch) => {
    if (!match.is_dir) return folder.onOpenFile(match.path);
    onReveal(match.path.replace(/\/$/, ""));
    setQuery("");
  };
  // Rows of an earlier search stay until the new ones arrive, but Enter waits.
  const settled = found?.token === token;
  return (
    <>
      <div class="workbench-search" hidden={hidden}>
        <SearchIcon size={14} />
        <input
          type="text"
          value={query}
          disabled={!cwd}
          spellcheck={false}
          autocomplete="off"
          placeholder={zh ? "按文件名搜索" : "Search files by name"}
          aria-label={zh ? "按文件名搜索" : "Search files by name"}
          onInput={(e) => setQuery(e.currentTarget.value)}
          onKeyDown={(e) => {
            if (e.isComposing) return;
            if (e.key === "Escape" && query) {
              e.preventDefault();
              setQuery("");
            } else if (e.key === "Enter" && settled && found!.matches.length) {
              e.preventDefault();
              choose(found!.matches[0]);
            }
          }}
        />
        {query && <button aria-label={zh ? "清除搜索" : "Clear search"} onClick={(e) => {
          e.currentTarget.parentElement?.querySelector("input")?.focus();
          setQuery("");
        }}><CloseIcon size={12} /></button>}
      </div>
      <div class="workbench-tree" hidden={hidden || !!token} aria-label={zh ? "文件列表" : "File list"}>
        <FolderRows key={folder.session} {...folder} seen={seen.current} path="" depth={0} />
      </div>
      {token && <div class="workbench-results" hidden={hidden} aria-label={zh ? "搜索结果" : "Search results"} aria-busy={!settled}>
        {!found && <p role="status">{zh ? "正在搜索…" : "Searching…"}</p>}
        {found?.error && <p role="alert" class="workbench-error">{found.error}</p>}
        {settled && !found!.error && !found!.matches.length && <p role="status">{zh
          ? "没有匹配的文件。被 .gitignore 忽略的文件不在搜索范围内。"
          : "No matching files. Files ignored by .gitignore are not searched."}</p>}
        {found?.matches.map((match) => {
          const path = match.path.replace(/\/$/, "");
          const cut = path.lastIndexOf("/");
          return (
            <button key={match.path} title={path} onClick={() => choose(match)}>
              {match.is_dir ? <FolderIcon size={14} /> : <FileIcon size={14} />}
              <span class="workbench-tree-name">{path.slice(cut + 1)}</span>
              {cut > 0 && <span class="workbench-result-folder">{path.slice(0, cut)}</span>}
            </button>
          );
        })}
        {found?.more && <p role="status">{zh
          ? `只显示前 ${found.matches.length} 个，继续输入可缩小范围。`
          : `Showing the first ${found.matches.length}. Keep typing to narrow them down.`}</p>}
      </div>}
    </>
  );
}
