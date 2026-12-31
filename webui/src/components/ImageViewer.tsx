import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { createPortal } from 'preact/compat';
import { useT } from '../settings';
import { ChevronDown, CloseIcon, DownloadIcon } from './icons';

export interface ViewerImage { src: string; alt: string; filename: string }

/**
 * One full-screen viewer for every picture on the page: attachments, images in
 * the conversation, files in the workspace. It shows what is already loaded and
 * never uploads or fetches anything.
 *
 * A native modal dialog, so focus stays inside and returns to where it came from.
 */
export function ImageViewer({ images, index, onIndex, onClose }: {
  images: ViewerImage[]; index: number; onIndex: (index: number) => void; onClose: () => void;
}) {
  const t = useT();
  const dialog = useRef<HTMLDialogElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  // Where in the picture it was clicked, as a share of its size.
  const aim = useRef({ x: 0.5, y: 0.5 });
  const image = images[index];
  // Each remembers which picture it is about, so the next one starts fitted. An
  // effect that reset them could run after a fast image had already loaded.
  const [enlarged, setEnlarged] = useState<string | null>(null);
  const [larger, setLarger] = useState<string | null>(null);
  const actualSize = !!image && enlarged === image.src;
  const zoomable = !!image && larger === image.src;
  useEffect(() => {
    if (dialog.current && !dialog.current.open) dialog.current.showModal();
  }, []);
  useLayoutEffect(() => {
    const view = stage.current;
    if (!actualSize || !view) return;
    // Keep the clicked spot in view, and let the arrow keys scroll from here.
    const picture = view.querySelector('img')!;
    view.scrollLeft = picture.offsetLeft + picture.offsetWidth * aim.current.x - view.clientWidth / 2;
    view.scrollTop = picture.offsetTop + picture.offsetHeight * aim.current.y - view.clientHeight / 2;
    view.focus({ preventScroll: true });
  }, [actualSize]);
  if (!image) return null;

  const go = (step: number) => { if (images[index + step]) onIndex(index + step); };
  const measure = (element: HTMLImageElement) => {
    if (!actualSize) setLarger(element.naturalWidth > element.clientWidth + 1 || element.naturalHeight > element.clientHeight + 1 ? image.src : null);
  };
  return createPortal(<dialog ref={dialog} class={`message-image-preview${actualSize ? ' is-actual-size' : ''}`}
    aria-label={t('chat.previewImage', { n: index + 1 })}
    onClose={onClose}
    onClick={event => {
      // Anywhere around the picture closes; the picture and the controls do not.
      if (!(event.target as Element).closest('img, button, a')) dialog.current?.close();
    }}
    onKeyDown={event => {
      if (event.key === 'Escape') event.stopPropagation();
      const step = event.key === 'ArrowLeft' ? -1 : event.key === 'ArrowRight' ? 1 : 0;
      // Zoomed in, the arrows scroll the picture instead.
      if (step && !actualSize) { event.preventDefault(); event.stopPropagation(); go(step); }
    }}>
    <div class="message-image-bar">
      {images.length > 1 && <span class="message-image-count" role="status">{index + 1} / {images.length}</span>}
      <a class="message-image-control" href={image.src} download={image.filename}
        title={t('filePreview.download')} aria-label={t('filePreview.download')}><DownloadIcon size={18} /></a>
      <button type="button" class="message-image-control message-image-close" autoFocus onClick={() => dialog.current?.close()}
        title={t('chat.closeImagePreview')} aria-label={t('chat.closeImagePreview')}><CloseIcon size={18} /></button>
    </div>
    <div class="message-image-stage" ref={stage} tabIndex={-1}>
      <img key={image.src} src={image.src} alt={image.alt} class={zoomable ? 'is-zoomable' : undefined}
        onLoad={event => measure(event.currentTarget)}
        onClick={event => {
          if (actualSize) { setEnlarged(null); return; }
          if (!zoomable) return;
          const box = event.currentTarget.getBoundingClientRect();
          aim.current = { x: (event.clientX - box.left) / box.width, y: (event.clientY - box.top) / box.height };
          setEnlarged(image.src);
        }} />
    </div>
    {/* aria-disabled: a button that goes `disabled` under the focus takes the arrow keys with it. */}
    {images.length > 1 && <>
      <button type="button" class="message-image-control message-image-step is-previous" aria-disabled={index === 0}
        onClick={() => go(-1)} title={t('chat.previousImage')} aria-label={t('chat.previousImage')}><ChevronDown size={20} /></button>
      <button type="button" class="message-image-control message-image-step is-next" aria-disabled={index === images.length - 1}
        onClick={() => go(1)} title={t('chat.nextImage')} aria-label={t('chat.nextImage')}><ChevronDown size={20} /></button>
    </>}
  </dialog>, document.body);
}
