import { useEffect, useState } from 'preact/hooks';
import { dismissToast, subscribeToasts, toastDuration, type ToastItem } from '../lib/toast';
import { Notice } from './Notice';

function Toast({ item }: { item: ToastItem }) {
  const [held, setHeld] = useState(false);
  useEffect(() => {
    if (held) return;
    const timer = window.setTimeout(() => dismissToast(item.id), toastDuration(item.tone));
    return () => window.clearTimeout(timer);
  }, [held, item.id, item.tone]);
  return <div class="toast" onPointerEnter={() => setHeld(true)} onPointerLeave={() => setHeld(false)}
    onFocusIn={() => setHeld(true)} onFocusOut={() => setHeld(false)}>
    <Notice tone={item.tone} onDismiss={() => dismissToast(item.id)}>{item.text}</Notice>
  </div>;
}

export function Toasts() {
  const [items, setItems] = useState<ToastItem[]>([]);
  useEffect(() => subscribeToasts(setItems), []);
  if (!items.length) return null;
  return <div class="toast-stack">{items.map(item => <Toast key={item.id} item={item} />)}</div>;
}
