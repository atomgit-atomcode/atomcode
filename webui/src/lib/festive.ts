// The holiday decoration's dates, by the viewer's own calendar. The terminal
// keeps the same ones in `crates/atomcode-tui/src/festive.rs`; the greetings
// name the year, so another year needs new words as well as new dates.

export type Season = 'newyear' | 'spring';

const WINDOWS: { season: Season; from: number; to: number }[] = [
  { season: 'newyear', from: 20270101, to: 20270110 },
  { season: 'spring', from: 20270201, to: 20270221 },
];

/** The decoration for this local day, first and last day both included. */
export function seasonOn(date: Date): Season | null {
  const day = date.getFullYear() * 10000 + (date.getMonth() + 1) * 100 + date.getDate();
  return WINDOWS.find((w) => day >= w.from && day <= w.to)?.season ?? null;
}
