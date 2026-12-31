/** What is sent for a typed search. Paths found there use `/`; on a
 *  Windows workspace they may be typed with backslashes. */
export function searchToken(query: string, cwd: string): string {
  const text = query.trim();
  return (/^[A-Za-z]:|^\\\\/.test(cwd) ? text.replace(/\\/g, '/') : text).replace(/^(?:\.?\/)+/, '');
}
