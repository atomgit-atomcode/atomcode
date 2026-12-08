import type { ComponentChildren } from 'preact';
import { useRef, useState } from 'preact/hooks';
import { useLanguage } from '../settings';

export interface FloatRect { x:number; y:number; width:number; height:number }
type Gesture = 'move' | 'resize';

function adjusted(rect:FloatRect, gesture:Gesture, dx:number, dy:number):FloatRect {
  const {x,y,width,height} = rect;
  if (gesture === 'move') return {...rect,
    x:Math.max(0,Math.min(innerWidth-width,x+dx)),
    y:Math.max(0,Math.min(innerHeight-height,y+dy))};
  return {...rect,width:Math.min(innerWidth-x,Math.max(220,width+dx)),
    height:Math.min(innerHeight-y,Math.max(140,height+dy))};
}

export function DshPanelFrame({rect,order,level,visible,title,commit,children}:{
  rect?:FloatRect; order?:number; level?:number; visible:boolean; title:string;
  commit?:(rect:FloatRect) => void; children:ComponentChildren;
}) {
  const zh = useLanguage() === 'zh';
  const panel = useRef<HTMLDivElement>(null);
  const drag = useRef<{pointer:number; x:number; y:number; initial:FloatRect; gesture:Gesture}>();
  const [preview,setPreview] = useState<FloatRect>();
  const position = preview ?? rect;
  const measured = () => {
    const {x,y,width,height} = panel.current!.getBoundingClientRect();
    return {x,y,width,height};
  };
  function handle(gesture:Gesture) {
    return {
      onPointerDown(e:PointerEvent) {
        if (drag.current || e.button !== 0 || !e.isPrimary) return;
        (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
        drag.current = {pointer:e.pointerId,x:e.clientX,y:e.clientY,initial:measured(),gesture};
      },
      onPointerMove(e:PointerEvent) {
        const d = drag.current;
        if (d?.pointer === e.pointerId) setPreview(adjusted(d.initial,d.gesture,e.clientX-d.x,e.clientY-d.y));
      },
      onPointerUp(e:PointerEvent) {
        const d = drag.current;
        if (!d || d.pointer !== e.pointerId) return;
        if (e.clientX !== d.x || e.clientY !== d.y)
          commit?.(adjusted(d.initial,d.gesture,e.clientX-d.x,e.clientY-d.y));
        drag.current = undefined;
        setPreview(undefined);
      },
      onLostPointerCapture(e:PointerEvent) {
        if (drag.current?.pointer !== e.pointerId) return;
        drag.current = undefined;
        setPreview(undefined);
      },
      onKeyDown(e:KeyboardEvent) {
        const step = e.shiftKey ? 1 : 10;
        const delta:Record<string,[number,number]> = {ArrowLeft:[-step,0],ArrowRight:[step,0],ArrowUp:[0,-step],ArrowDown:[0,step]};
        if (!delta[e.key]) return;
        e.preventDefault();
        commit?.(adjusted(measured(),gesture,...delta[e.key]));
      },
    };
  }
  // The iframe keeps this parent and its position among the children in both modes.
  return <div ref={panel} class="dsh-panel-frame" data-floating={rect ? 'true' : undefined}
    style={{display:visible ? 'flex' : 'none',order,flex:order === 2 ? 'var(--dsh-pane-right,1) 1 0px' : 'var(--dsh-pane-left,1) 1 0px',
      ...(position ? {position:'fixed' as const,zIndex:level,left:`clamp(0px, ${position.x}px, 100vw - ${position.width}px)`,
        top:`clamp(0px, ${position.y}px, 100dvh - ${position.height}px)`,width:`min(100vw, ${position.width}px)`,height:`min(100dvh, ${position.height}px)`} : {})}}>
    {rect && <button class="dsh-float-title" aria-label={zh ? '移动浮动窗格' : 'Move floating pane'} {...handle('move')}>{title}</button>}
    {children}
    {rect && <button class="dsh-float-resize" aria-label={zh ? '调整浮动窗格大小' : 'Resize floating pane'} {...handle('resize')}>⤡</button>}
  </div>;
}
