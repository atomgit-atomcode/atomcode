/** Everything the page shows while something is under way. */

/** The product's own atom at work: an electron on its orbit around a nucleus. */
export function WorkingMark() {
  return <span class="working-mark" aria-hidden="true"><span class="working-mark-orbit" /></span>;
}

/** Room for a list that is on its way. Appears late, so a fast answer never flashes it. */
export function SkeletonRows({ label, count = 4 }: { label: string; count?: number }) {
  return <div class="skeleton skeleton-rows" role="status" aria-label={label}>
    {Array.from({ length: count }, (_, row) => <span key={row} class="skeleton-line" />)}
  </div>;
}

/** A conversation's shape — a question, then an answer — in the lane it will fill. */
export function SkeletonConversation({ label }: { label: string }) {
  return <div class="skeleton skeleton-conversation" role="status" aria-label={label}>
    {[0, 1].map(turn => <div key={turn} class="skeleton-turn">
      <span class="skeleton-line skeleton-question" />
      <span class="skeleton-line" /><span class="skeleton-line" /><span class="skeleton-line" />
    </div>)}
  </div>;
}
