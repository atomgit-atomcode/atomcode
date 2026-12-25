/** Beside a centred conversation, beside one that has moved over, or on top. */
export type InfoPlacement = 'free' | 'shift' | 'over';

/** 320px panel, 12px from the edge, 12px from the text. */
const PANEL = 344;
const COMPOSER = 780;
/** The narrowest conversation still worth reading next to the panel. */
const NARROW_CHAT = 600;

export function infoPlacement(columnWidth: number): InfoPlacement {
  if (columnWidth >= COMPOSER + 2 * PANEL) return 'free';
  return columnWidth >= NARROW_CHAT + PANEL ? 'shift' : 'over';
}

/** 950 → "950", 29400 → "29.4k", 128000 → "128k", 1048576 → "1M". */
export function compactTokens(count: number): string {
  const short = (value: number) => String(Number(value.toFixed(value < 100 ? 1 : 0)));
  if (count < 1000) return String(count);
  return count < 999_500 ? `${short(count / 1000)}k` : `${short(count / 1_000_000)}M`;
}
