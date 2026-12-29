// Messages typed during a turn, waiting to run after it (issue #1909).
//
// Drawn as cards above the composer. A card the person leaves alone runs as a
// turn of its own once the running turn ends normally; 「引导」 hands it to the
// running turn now without stopping it (a steer); 「删除」 drops it. A stopped
// or failed turn hands its active queue back to the composer. Recovered drafts
// stay separate and require an explicit send or discard.
import { useT } from '../settings';

export interface QueuedCardItem {
  id: string;
  text: string;
  /** How many pictures ride with it. */
  images: number;
  recovered?: boolean;
}

export function QueuedCards({
  items,
  onSteer,
  onRemove,
  draftBusy,
}: {
  draftBusy?: boolean;
  items: QueuedCardItem[];
  /** Absent where the transport cannot steer a running turn (`/chat`). */
  onSteer?: (id: string) => void;
  onRemove: (id: string) => void;
}) {
  const t = useT();
  if (items.length === 0) return null;
  return (
    <div class="queued-cards" role="list" aria-label={t('chat.queued')}>
      {items.map((item) => (
        <div class="queued-card" role="listitem" key={item.id}>
          {!item.recovered && <span class="queued-card-icon" aria-hidden="true">⇥</span>}
          <span class={item.recovered ? 'queued-card-draft' : 'queued-card-text'} title={item.text}>
            {item.recovered ? <><strong>{t('chat.recoveredDraft')}</strong><br />{item.text}</> : item.text.split('\n')[0]}
            {item.images > 0 && (
              <span class="queued-card-images">{t('chat.queuedImages', { count: item.images })}</span>
            )}
          </span>
          {onSteer && (
            <button
              type="button"
              class="queued-card-steer"
              onClick={() => onSteer(item.id)}
              disabled={item.recovered && draftBusy}
              title={item.recovered ? t('chat.send') : t('chat.queueSteerTitle')}
            >
              {item.recovered ? t('chat.send') : '↳ ' + t('chat.queueSteer')}
            </button>
          )}
          <button
            type="button"
            class="queued-card-remove"
            onClick={() => onRemove(item.id)}
            title={item.recovered ? t('chat.discardDraft') : t('chat.removeQueued')}
            aria-label={item.recovered ? t('chat.discardDraft') : t('chat.removeQueued')}
          >
            {item.recovered ? t('chat.discardDraft') : '×'}
          </button>
        </div>
      ))}
    </div>
  );
}
