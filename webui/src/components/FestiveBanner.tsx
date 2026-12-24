// A small holiday picture above the new-chat greeting: fireworks at New Year,
// lanterns between two strings of firecrackers at Spring Festival. It plays once
// when the page opens and then stands still, takes no clicks, and is hidden by
// CSS where the window is too short to spare the room.
import { useEffect, useRef, useState } from 'preact/hooks';
import { previewSeason, seasonOn, type Season } from '../lib/festive';
import { useSettings } from '../settings';

const W = 420;
const H = 84;
type Side = 'left' | 'right';
const PLAY_MS = 2400;
const RED = '#d9252b';
const RED_DARK = '#a5121a';
const GOLD = '#e0a020';
const GLOW = '#ffe08a';
// Middling tones, so one set reads on the light and the dark page alike.
const SPARKS = ['#d99a1c', '#3b8fe8', '#9a6be0', '#e8604c', '#1fa386'];

type Ctx = CanvasRenderingContext2D;
const clamp = (x: number) => Math.max(0, Math.min(1, x));
const easeOut = (x: number) => 1 - (1 - x) ** 3;
/** The same scatter every time, so a repaint does not shuffle the sparks. */
const scatter = (n: number) => {
  const x = Math.sin(n * 127.1) * 43758.5453;
  return x - Math.floor(x);
};

function line(g: Ctx, x0: number, y0: number, x1: number, y1: number) {
  g.beginPath();
  g.moveTo(x0, y0);
  g.lineTo(x1, y1);
  g.stroke();
}

function fireworks(g: Ctx, ms: number, side?: Side) {
  const bursts = [
    [44, 50, 22],
    [124, 34, 28],
    [210, 40, 34],
    [296, 34, 28],
    [376, 50, 22],
  ];
  g.lineCap = 'round';
  bursts.forEach(([cx, cy, reach], i) => {
    // The compact greeting takes the centre burst's place.
    if (side === 'left' && i >= 2 || side === 'right' && i <= 2) return;
    const since = ms - i * 300;
    if (since < 0) return;
    g.strokeStyle = g.fillStyle = SPARKS[i % SPARKS.length];
    if (since < 350) {
      const y = H - (H - cy) * easeOut(since / 350);
      g.lineWidth = 2;
      line(g, cx, y, cx, Math.min(H, y + 10));
      return;
    }
    const open = easeOut(clamp((since - 350) / 700)) * reach;
    g.lineWidth = 1.4;
    for (let ray = 0; ray < 16; ray++) {
      const angle = (ray / 16) * Math.PI * 2;
      const r = open * (ray % 2 ? 1 : 0.68);
      const [x, y] = [Math.cos(angle), Math.sin(angle)];
      line(g, cx + x * open * 0.26, cy + y * open * 0.26, cx + x * r * 0.8, cy + y * r * 0.8);
      g.beginPath();
      g.arc(cx + x * r, cy + y * r, 1.5, 0, Math.PI * 2);
      g.fill();
    }
  });
}

/** One hanging string of firecrackers, burnt from the bottom up and then whole again. */
function firecrackers(g: Ctx, cx: number, ms: number) {
  const pairs = 5;
  const step = 12;
  const done = ms >= PLAY_MS;
  const fuse = done ? pairs + 1 : pairs + 1 - (pairs + 2.5) * clamp(ms / (PLAY_MS * 0.85));
  g.strokeStyle = GOLD;
  g.lineWidth = 1.4;
  if (fuse > 0) line(g, cx, 0, cx, 8 + Math.min(pairs, fuse) * step);
  for (let i = 0; i < pairs; i++) {
    for (const side of [-1, 1]) {
      const y = 8 + i * step;
      const age = fuse - i - 0.6;
      if (age >= 0) {
        g.save();
        g.translate(cx + side * 2, y);
        g.rotate(-side * 0.65);
        g.fillStyle = RED;
        g.fillRect(-2.5, 0, 5, 13);
        g.fillStyle = RED_DARK;
        g.fillRect(1.2, 0, 1.3, 13);
        g.fillStyle = GOLD;
        g.fillRect(-2.5, 1.5, 5, 1.6);
        g.fillRect(-2.5, 10, 5, 1.6);
        g.restore();
      } else if (!done && age > -1.8) {
        const p = -age / 1.8;
        g.globalAlpha = 1 - p;
        for (let k = 0; k < 6; k++) {
          const angle = scatter(i * 17 + k + side) * Math.PI * 2;
          const r = 4 + p * 16 * scatter(k + i);
          g.fillStyle = k % 2 ? GOLD : RED;
          g.fillRect(cx + side * 5 + Math.cos(angle) * r, y + Math.sin(angle) * r + p * p * 12, 2.2, 2);
        }
        g.globalAlpha = 1;
      }
    }
  }
}

function lanterns(g: Ctx, ms: number, word: string) {
  firecrackers(g, 20, ms);
  firecrackers(g, W - 20, ms);
  const [x0, x1] = [56, W - 56];
  const sag = (u: number) => 4 + 12 * (1 - (2 * u - 1) ** 2);
  g.strokeStyle = GOLD;
  g.lineWidth = 1.4;
  g.beginPath();
  for (let k = 0; k <= 32; k++) g.lineTo(x0 + ((x1 - x0) * k) / 32, sag(k / 32));
  g.stroke();
  const [rx, ry] = [18, 14.5];
  for (let i = 0; i < 5; i++) {
    const u = (i + 0.5) / 5;
    const cx = x0 + (x1 - x0) * u;
    const top = sag(u);
    const cy = top + 7 + ry;
    const lit = clamp((ms - 150 - i * 320) / 350);
    if (lit > 0) {
      const glow = g.createRadialGradient(cx, cy, ry * 0.6, cx, cy, rx * 1.75);
      glow.addColorStop(0, 'rgba(255,140,50,.4)');
      glow.addColorStop(1, 'rgba(255,140,50,0)');
      g.globalAlpha = lit;
      g.fillStyle = glow;
      g.fillRect(cx - rx * 1.75, cy - rx * 1.75, rx * 3.5, rx * 3.5);
    }
    g.globalAlpha = 0.4 + 0.6 * lit;
    g.strokeStyle = GOLD;
    g.lineWidth = 1.4;
    line(g, cx, top, cx, cy - ry);
    for (const d of [-3, 0, 3]) line(g, cx + d, cy + ry, cx + d, cy + ry + (d ? 9 : 12));
    g.fillStyle = RED;
    g.beginPath();
    g.ellipse(cx, cy, rx, ry, 0, 0, Math.PI * 2);
    g.fill();
    g.strokeStyle = RED_DARK;
    g.lineWidth = 1;
    g.beginPath();
    g.ellipse(cx, cy, rx * 0.72, ry, 0, 0, Math.PI * 2);
    g.stroke();
    g.fillStyle = GOLD;
    g.fillRect(cx - 7, cy - ry - 2, 14, 4);
    g.fillRect(cx - 7, cy + ry - 2, 14, 4);
    g.fillStyle = GLOW;
    g.font = "700 14px 'PingFang SC','Microsoft YaHei','Noto Sans CJK SC',sans-serif";
    g.textAlign = 'center';
    g.textBaseline = 'middle';
    g.fillText(word, cx, cy + 0.5);
    g.globalAlpha = 1;
  }
}

// `word` is blank where the language does not imply a Chinese font on the machine.
function Picture({ season, word, side }: { season: Season; word: string; side?: Side }) {
  const ref = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const canvas = ref.current;
    const g = canvas?.getContext('2d');
    if (!canvas || !g) return;
    const scale = Math.max(2, window.devicePixelRatio || 1);
    const width = side ? 168 : W;
    canvas.width = width * scale;
    canvas.height = H * scale;
    const paint = (ms: number) => {
      g.setTransform(scale, 0, 0, scale, 0, 0);
      g.clearRect(0, 0, width, H);
      if (side === 'right') g.translate(width - W, 0);
      if (season === 'spring') lanterns(g, ms, word);
      else fireworks(g, ms, side);
    };
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      paint(PLAY_MS);
      return;
    }
    let start = 0;
    let frame = requestAnimationFrame(function step(now: number) {
      start ||= now;
      const ms = Math.min(PLAY_MS, now - start);
      paint(ms);
      if (ms < PLAY_MS) frame = requestAnimationFrame(step);
    });
    return () => cancelAnimationFrame(frame);
  }, [season, word, side]);
  return <canvas ref={ref} class="landing-festive-art" data-side={side} aria-hidden="true" />;
}

export function FestiveBanner({ compact = false }: { compact?: boolean }) {
  const { festive, lang, t } = useSettings();
  const [preview] = useState(() => previewSeason(location.search));
  const [today] = useState(() => seasonOn(new Date()));
  // One asked for by name is shown whatever the date and the setting say.
  const season = preview ?? (festive ? today : null);
  if (!season) return null;
  const split = compact && season === 'newyear';
  const word = lang === 'zh' ? '福' : '';
  return (
    <div class={compact ? 'landing-festive festive-compact' : 'landing-festive'} data-preview={preview ?? undefined}>
      <Picture season={season} word={word} side={split ? 'left' : undefined} />
      <span>{t(split ? 'festive.newyearCompact' : season === 'spring' ? 'festive.spring' : 'festive.newyear')}</span>
      {split && <Picture season={season} word={word} side="right" />}
    </div>
  );
}
