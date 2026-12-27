import { useCallback, useEffect, useRef } from 'preact/hooks';

/**
 * Marks a composer whose toolbar must stay expanded.
 */
export const COMPOSER_TOOLBAR_HELD = 'toolbar-held';

/** What the hold needs from a composer: a way to mark and unmark it. */
export interface ComposerHoldTarget {
  mark: () => void;
  unmark: () => void;
}

/**
 * Runs a task after the pending click and hands back a cancel function.
 *
 * The contract is deliberately "returns a cancel function" rather than "returns
 * whatever the timer API returns": the core has to be able to drop a stale
 * release, and a timer id cannot express that.
 */
export type ComposerHoldDefer = (task: () => void) => () => void;

export interface ComposerHoldCoreOptions {
  defer: ComposerHoldDefer;
  /**
   * Subscribes to releases that happen anywhere in the document. The pointer
   * that initiated the gesture is passed along so a second finger's release
   * does not end a hold that the first finger still owns.
   */
  watch: (onPointer: (kind: 'up' | 'cancel', pointerId?: number) => void) => () => void;
}

export interface ComposerToolbarHoldCore {
  press: (composer: ComposerHoldTarget | null) => void;
  lift: () => void;
  cancel: () => void;
  dispose: () => void;
}

/**
 * The hold core, free of DOM and timer APIs so it can be unit tested.
 *
 * The mobile composer collapses on `:focus-within` alone. Tapping one of its
 * controls dismisses the soft keyboard and blurs the field — on iOS Safari a
 * tapped button does not take focus in exchange — so the toolbar collapses out
 * from under the tap: the control becomes `display:none` and its click never
 * reaches it.
 *
 * The hold is a marker on the composer rather than a focus change, because the
 * collapse rule can exclude a marker but not "a focus that may be taken away
 * again": the blur follows the tap and outlives any focus the tap tried to
 * claim. Cancelling the press instead would suppress the emulated click, and
 * the menus close on mousedown.
 *
 * The marker is set and cleared on the DOM directly. The blur that collapses
 * the composer happens between events, so the mark has to be in place before
 * the browser restyles — a state update would land too late.
 */
export function createComposerToolbarHoldCore(
  options: ComposerHoldCoreOptions,
): ComposerToolbarHoldCore {
  let held: ComposerHoldTarget | null = null;
  // A press that is released before the next task leaves a pending release
  // behind. A newer press must not be undone by that stale release, so the
  // pending task is dropped whenever the held target changes.
  let pending: (() => void) | null = null;
  let unwatch: (() => void) | null = null;

  const release = () => {
    const target = held;
    held = null;
    if (pending) {
      pending();
      pending = null;
    }
    if (unwatch) {
      unwatch();
      unwatch = null;
    }
    target?.unmark();
  };

  // The click is dispatched right after the pointerup, so the mark has to
  // outlive this task. A menu that opened keeps the composer expanded on its
  // own; a press that never became a click releases the mark here.
  const releaseLater = () => {
    const target = held;
    if (!target) return;
    // A second release must not leave the first one scheduled: the older task
    // would fire under the newer press and drop the mark too early.
    if (pending) {
      pending();
      pending = null;
    }
    pending = options.defer(() => {
      pending = null;
      if (held === target) release();
    });
  };

  const hold = (composer: ComposerHoldTarget | null) => {
    if (pending) {
      pending();
      pending = null;
    }
    if (held && held !== composer) held.unmark();
    held = composer;
    // One subscription per hold. A previous press on the same composer would
    // otherwise leave a second subscription behind, and every release would
    // then run the release path twice.
    if (unwatch) {
      unwatch();
      unwatch = null;
    }
    if (!composer) return;
    composer.mark();
    unwatch = options.watch(kind => {
      if (kind === 'cancel') release();
      else releaseLater();
    });
  };

  return {
    press: hold,
    lift: releaseLater,
    cancel: release,
    dispose: release,
  };
}

export interface ComposerToolbarHold {
  onPointerDown: (event: { currentTarget: HTMLElement; pointerId?: number }) => void;
  onPointerUp: () => void;
  onPointerCancel: () => void;
}

/**
 * The holds that are currently placed on each composer.
 *
 * The composer carries several controls — model, mode, attach, send — and
 * each of them owns its own hold, but they all mark the same composer with
 * the same class. The marker therefore belongs to the composer, not to
 * whichever control touched it last: a release that belongs to an older
 * control must not take the marker away from a control that is still held.
 *
 * A `WeakMap` keyed by the composer holds the claims, so a composer that
 * goes away takes its claims with it.
 */
const holders = new WeakMap<Element, Set<object>>();

export interface ComposerHoldDomOptions {
  defer: ComposerHoldDefer;
  /** The composer that owns a pressed control, if any. */
  composerOf: (control: HTMLElement) => Element | null;
  /** Subscribes to releases that happen anywhere in the document. */
  watch: (onPointer: (kind: 'up' | 'cancel', pointerId?: number) => void) => () => void;
}

/**
 * Wires the hold core to the DOM. Everything the DOM offers comes in as an
 * option, so the wiring itself is unit testable.
 */
export function createComposerToolbarHoldDom(
  options: ComposerHoldDomOptions,
): ComposerToolbarHold & { dispose: () => void } {
  // The pointer that started the current press. Document-level releases from
  // any other pointer (a second finger touching another control) must not end
  // this hold.
  let pressedPointerId: number | null = null;
  const core = createComposerToolbarHoldCore({
    defer: options.defer,
    watch: onPointer =>
      options.watch((kind, pointerId) => {
        if (pointerId !== undefined && pressedPointerId !== null && pointerId !== pressedPointerId) return;
        onPointer(kind);
      }),
  });

  // The claim this instance owns on the composer it last pressed. A release
  // only gives up that claim, so a control that is still held keeps the
  // marker even when another control lets go first.
  let claim: { element: Element; token: object } | null = null;

  // Gives up one claim. The marker stays while any other claim is alive on
  // the same composer.
  const releaseClaim = (element: Element, token: object) => {
    const owners = holders.get(element);
    if (!owners) return;
    owners.delete(token);
    // The marker belongs to the composer: it stays while any control holds
    // it, and goes only when the last holder lets go.
    if (owners.size === 0) {
      holders.delete(element);
      element.classList.remove(COMPOSER_TOOLBAR_HELD);
    }
  };

  const giveUp = () => {
    if (!claim) return;
    const { element, token } = claim;
    claim = null;
    pressedPointerId = null;
    releaseClaim(element, token);
  };

  const onPointerDown = (event: { currentTarget: HTMLElement; pointerId?: number }) => {
    const element = options.composerOf(event.currentTarget);
    if (!element) {
      core.press(null);
      giveUp();
      return;
    }
    // A new press takes over this instance's claim; the previous one has
    // already been given up by the core.
    giveUp();
    pressedPointerId = typeof event.pointerId === 'number' ? event.pointerId : null;
    const token = {};
    let owners = holders.get(element);
    if (!owners) {
      owners = new Set();
      holders.set(element, owners);
    }
    owners.add(token);
    const mine = { element, token };
    claim = mine;
    core.press({
      mark: () => element.classList.add(COMPOSER_TOOLBAR_HELD),
      // Bound to this press's claim: the core may release an earlier press
      // while a newer one is already in place, and that older release must
      // not give up the newer claim.
      unmark: () => {
        releaseClaim(mine.element, mine.token);
        if (claim === mine) {
          claim = null;
          pressedPointerId = null;
        }
      },
    });
  };

  return {
    onPointerDown,
    onPointerUp: () => core.lift(),
    onPointerCancel: () => core.cancel(),
    dispose: () => {
      core.dispose();
      giveUp();
    },
  };
}

/**
 * Holds the mobile composer expanded while one of its controls is pressed.
 *
 * A press that is released outside the control — a drag that slides off the
 * button — never delivers `pointerup` to the control, so the hold also
 * watches the document; otherwise the mark would stay and the composer would
 * never collapse again.
 */
export function useComposerToolbarHold(): ComposerToolbarHold {
  const hold = useRef<(ComposerToolbarHold & { dispose: () => void }) | null>(null);
  if (!hold.current) {
    hold.current = createComposerToolbarHoldDom({
      defer: task => {
        // Touch-generated clicks may arrive in a later task than pointerup.
        // Keep the target visible until that click finishes. If the gesture
        // produces no click (for example a drag), release the hold anyway.
        let timer: number;
        const cleanup = () => {
          window.clearTimeout(timer);
          document.removeEventListener('click', clicked, true);
        };
        const finish = () => { cleanup(); task(); };
        const clicked = () => {
          document.removeEventListener('click', clicked, true);
          window.clearTimeout(timer);
          timer = window.setTimeout(finish, 0);
        };
        document.addEventListener('click', clicked, true);
        timer = window.setTimeout(finish, 500);
        return cleanup;
      },
      composerOf: control => control.closest('.input-box'),
      watch: onPointer => {
        const release = (event: PointerEvent) => onPointer('up', event.pointerId);
        const cancel = (event: PointerEvent) => onPointer('cancel', event.pointerId);
        document.addEventListener('pointerup', release);
        document.addEventListener('pointercancel', cancel);
        return () => {
          document.removeEventListener('pointerup', release);
          document.removeEventListener('pointercancel', cancel);
        };
      },
    });
  }

  const onPointerDown = useCallback(
    (event: { currentTarget: HTMLElement }) => hold.current?.onPointerDown(event),
    [],
  );
  const onPointerUp = useCallback(() => hold.current?.onPointerUp(), []);
  const onPointerCancel = useCallback(() => hold.current?.onPointerCancel(), []);

  useEffect(() => () => hold.current?.dispose(), []);

  return { onPointerDown, onPointerUp, onPointerCancel };
}
