import { useMemo, useState } from 'preact/hooks';
import type { ImageData } from '../api';
import { useT } from '../settings';
import { CloseIcon } from './icons';
import { ImageViewer, type ViewerImage } from './ImageViewer';

/**
 * The payloads as viewer images, rebuilt only when the attachments change. A
 * reply re-renders the conversation many times a second; handing the DOM a new
 * multi-megabyte string each time made it compare every picture in full.
 */
function useViewerImages(images: ImageData[] | undefined): ViewerImage[] {
  const t = useT();
  const label = t('tool.image', { n: '{n}' });
  return useMemo(() => (images ?? []).filter(image => !image.missing && image.data.length > 0).map((image, index) => ({
    src: `data:${image.media_type};base64,${image.data}`,
    alt: label.replace('{n}', String(index + 1)),
    filename: `image-${index + 1}.${image.media_type.split('/')[1]?.replace(/\+.*/, '').replace('jpeg', 'jpg') || 'png'}`,
  })), [images, label]);
}

/** Images in the conversation: one is shown at a readable size, several as even tiles. */
export function MessageImages({ images }: { images?: ImageData[] }) {
  const t = useT();
  const [selected, setSelected] = useState<number | null>(null);
  const available = useViewerImages(images);
  if (!available.length) return null;
  return <>
    <div class={`msg-images${available.length > 1 ? ' is-grid' : ''}`}>
      {available.map((item, index) => <button type="button" class="msg-image-button" key={index}
        onClick={() => setSelected(index)} aria-label={t('chat.previewImage', { n: index + 1 })}>
        <img loading="lazy" decoding="async" class="msg-image" src={item.src} alt={item.alt} />
      </button>)}
    </div>
    {selected !== null && <ImageViewer images={available} index={selected} onIndex={setSelected} onClose={() => setSelected(null)} />}
  </>;
}

/** Images waiting in the composer: look at one before sending, or take it out. */
export function PendingImages({ images, onRemove }: { images: ImageData[]; onRemove: (index: number) => void }) {
  const t = useT();
  const [selected, setSelected] = useState<number | null>(null);
  const available = useViewerImages(images);
  if (!available.length) return null;
  return <div class="input-thumbs">
    {available.map((item, index) => <div key={index} class="input-thumb">
      <button type="button" class="input-thumb-open" onClick={() => setSelected(index)}
        aria-label={t('chat.previewImage', { n: index + 1 })}><img src={item.src} alt="" decoding="async" /></button>
      <button type="button" class="input-thumb-remove" onClick={() => onRemove(index)}
        title={t('attach.removeImage')} aria-label={t('attach.removeImage')}><CloseIcon size={10} /></button>
    </div>)}
    {selected !== null && <ImageViewer images={available} index={selected} onIndex={setSelected} onClose={() => setSelected(null)} />}
  </div>;
}
