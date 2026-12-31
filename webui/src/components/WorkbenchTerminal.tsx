import { useEffect, useRef, useState } from "preact/hooks";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { ApiCallError, workbenchRequest } from "../api";
import { useSettings } from "../settings";

/** The page's own colours, as they are now. */
function terminalTheme() {
  const style = getComputedStyle(document.documentElement);
  const color = (name: string) => style.getPropertyValue(name).trim();
  const foreground = color("--app-primary-foreground");
  return {
    background: color("--app-primary-background"),
    foreground,
    cursor: foreground,
    cursorAccent: color("--app-primary-background"),
    selectionBackground: "rgba(77, 132, 255, 0.3)",
  };
}

export function WorkbenchTerminal({
  session,
  id,
  onRestart,
}: {
  session: string;
  id: string;
  onRestart: () => Promise<void>;
}) {
  const { lang, theme } = useSettings();
  const terminal = useRef<Terminal | null>(null);
  const zh = lang === "zh";
  const host = useRef<HTMLDivElement>(null);
  const [error, setError] = useState("");
  /** Why reading fails now; what input was lost stays in `error`. */
  const [offline, setOffline] = useState("");
  const [exited, setExited] = useState(false);
  const [restarting, setRestarting] = useState(false);
  useEffect(() => {
    let finished = false;
    const term = new Terminal({
      cursorBlink: true,
      fontSize: 13,
      fontFamily: getComputedStyle(document.documentElement).getPropertyValue("--app-monospace-font-family").trim() || "monospace",
      scrollback: 3000,
      theme: terminalTheme(),
      // Programs pick colours for a dark screen; keep them readable on a light one.
      minimumContrastRatio: 4.5,
    });
    const fit = new FitAddon();
    terminal.current = term;
    term.loadAddon(fit);
    term.open(host.current!);
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    let offset = 0;
    let writes = Promise.resolve();
    let pendingWrites = 0;
    let losses = 0;
    const lose = (message: string) => {
      losses++;
      setError(message);
    };
    const send = (body: object) => {
      // Keep input bounded even when a proxy stalls. Never retry uncertain input.
      if (pendingWrites >= 128) {
        lose(
          zh
            ? "终端输入队列已满，请等待连接恢复。"
            : "Terminal input queue is full; wait for the connection.",
        );
        return;
      }
      pendingWrites++;
      const known = losses;
      writes = writes
        .then(async () => {
          if (stopped) return;
          await workbenchRequest<void>("terminals/" + id, {
            session_id: session,
            ...body,
          });
          // Only input typed after the loss: showing the message resizes the terminal.
          if ("input" in body && known === losses) setError("");
        })
        .catch((e) => {
          if (!stopped) lose(String(e));
        })
        .finally(() => {
          pendingWrites--;
        });
    };
    let buffered = "";
    let inputTimer: ReturnType<typeof setTimeout> | undefined;
    const input = term.onData((data) => {
      if (new TextEncoder().encode(buffered + data).length > 16384) {
        lose(
          zh
            ? "粘贴内容超过终端输入上限（16 KiB）。"
            : "Paste exceeds the 16 KiB terminal input limit.",
        );
        return;
      }
      if (finished) return;
      buffered += data;
      if (!inputTimer)
        inputTimer = setTimeout(() => {
          send({ input: buffered });
          buffered = "";
          inputTimer = undefined;
        }, 20);
    });
    const observer = new ResizeObserver(() => {
      if (!host.current?.clientWidth || !host.current?.clientHeight) return;
      fit.fit();
      send({ cols: term.cols, rows: term.rows });
    });
    observer.observe(host.current!);
    async function poll() {
      try {
        const result = await workbenchRequest<{
          bytes: number[];
          offset: number;
          truncated: boolean;
          finished: boolean;
          exit_code: number | null;
        }>(
          "terminals/" +
            id +
            "?" +
            new URLSearchParams({
              session_id: session,
              offset: String(offset),
            }),
        );
        if (stopped) return;
        setOffline("");
        if (result.truncated)
          term.write(
            zh
              ? "\r\n[较早的终端输出已过期]\r\n"
              : "\r\n[Earlier terminal output expired]\r\n",
          );
        term.write(new Uint8Array(result.bytes));
        offset = result.offset;
        if (result.finished && result.bytes.length === 0 && result.exit_code !== null) {
          finished = true;
          setExited(true);
          term.write(`\r\n[${zh ? "进程已退出，退出码" : "Process exited, code"}: ${result.exit_code}]\r\n`);
          return;
        }
        timer = setTimeout(poll, result.bytes.length === 65536 ? 0 : 250);
      } catch (e) {
        if (!stopped) {
          setOffline(String(e));
          if (!(e instanceof ApiCallError && e.status === 404))
            timer = setTimeout(poll, 2000);
        }
      }
    }
    void poll();
    return () => {
      stopped = true;
      clearTimeout(timer);
      clearTimeout(inputTimer);
      input.dispose();
      observer.disconnect();
      terminal.current = null;
      term.dispose();
    };
  }, [session, id]);
  useEffect(() => {
    const apply = () => {
      if (terminal.current) terminal.current.options.theme = terminalTheme();
    };
    // After the page itself has switched, whichever effect ran first.
    const frame = requestAnimationFrame(apply);
    const system = window.matchMedia("(prefers-color-scheme: light)");
    system.addEventListener("change", apply);
    return () => {
      cancelAnimationFrame(frame);
      system.removeEventListener("change", apply);
    };
  }, [theme]);
  return (
    <div class="workbench-terminal">
      {exited && <button disabled={restarting} onClick={async () => {
        setRestarting(true);
        try { await onRestart(); } catch (e) { setError(String(e)); }
        finally { setRestarting(false); }
      }}>{zh ? "重新启动终端" : "Restart terminal"}</button>}
      <div ref={host} class="workbench-terminal-host" />
      {(offline || error) && (
        <div role="alert" class="workbench-error">
          {offline || error}
        </div>
      )}
    </div>
  );
}
