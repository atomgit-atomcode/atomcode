import { test } from 'node:test';
import assert from 'node:assert';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import ts from 'typescript';

const root = process.cwd();

test('landing composer starts at two text rows and keeps shared auto-growth behavior', () => {
  const chat = readFileSync(join(root, 'src/components/Chat.tsx'), 'utf8');
  const css = readFileSync(join(root, 'src/styles/app.css'), 'utf8');

  assert.match(chat, /class="message-input"\s*\n\s*rows=\{2\}/);
  assert.match(css, /\.message-input\s*\{[^}]*min-height:\s*3em;/s);
  assert.doesNotMatch(css, /\.landing-inner \.message-input\s*\{[^}]*min-height:/s);
  assert.match(chat, /ta\.style\.height = Math\.min\(ta\.scrollHeight, 160\) \+ 'px';/);
  const inputPath = chat.slice(chat.indexOf('function commitComposerInput('), chat.indexOf('function handleCompositionStart('));
  assert.match(inputPath, /function handleInput\([\s\S]*?commitComposerInput\(ta\)/);
  assert.equal(inputPath.match(/ta\.scrollHeight/g)?.length, 1, 'each input triggers one layout measurement');
});

test('composer mirrors IME drafts without un-controlling the textarea', () => {
  const chat = readFileSync(join(root, 'src/components/Chat.tsx'), 'utf8');

  // Always controlled: Preact only writes dom.value when it differs from state,
  // so mirroring every input event (composition drafts included) never disturbs
  // the IME pre-edit buffer, and an unrelated re-render cannot write a stale
  // value back. The old `value={composing ? undefined : input}` un-control hack
  // could read a not-yet-committed ta.value at compositionend (WebKit) and then
  // force-write the stale value, wiping the just-committed IME text.
  assert.match(chat, /value=\{input\}/);
  assert.doesNotMatch(chat, /value=\{composing \? undefined : input\}/);
  // handleInput must mirror every input event — no composition early-return.
  assert.doesNotMatch(chat, /if \(composingRef\.current \|\| \(e as InputEvent\)\.isComposing\) return;/);
  // compositionend must not commit from ta.value; the trailing input event
  // (inputType=insertCompositionText) carries the final committed text.
  assert.doesNotMatch(chat, /function handleCompositionEnd[\s\S]*?commitComposerInput/);
  // The keydown guard that keeps menu navigation / Enter-to-send out of the IME
  // candidate window must stay (Safari reports composition as keyCode 229).
  assert.match(chat, /composingRef\.current \|\| e\.isComposing \|\| e\.keyCode === 229/);
  assert.match(chat, /onCompositionStart=\{handleCompositionStart\}/);
  assert.match(chat, /onCompositionEnd=\{handleCompositionEnd\}/);
});

test('landing review shortcut uses the supported review command', () => {
  const chat = readFileSync(join(root, 'src/components/Chat.tsx'), 'utf8');
  const i18n = readFileSync(join(root, 'src/i18n.ts'), 'utf8');

  assert.match(chat, /insert: '\/review '/);
  assert.doesNotMatch(chat, /insert: '\/code-review '/);
  assert.match(i18n, /'chat\.chipReviewHint': '[^']*\/review\b/);
  assert.doesNotMatch(i18n, /'chat\.chipReview(?:Hint)?': '[^']*\/code-review/);
});

test('mobile composer isolates selectors from the send tap target', () => {
  const chat = readFileSync(join(root, 'src/components/Chat.tsx'), 'utf8');
  const css = readFileSync(join(root, 'src/styles/app.css'), 'utf8');

  assert.match(chat, /class="input-footer-primary"/);
  assert.match(chat, /class="input-footer-actions"/);
  assert.match(chat, /class="input-turn-controls"/);
  assert.match(css, /@media \(max-width: 768px\)[\s\S]*?\.input-footer\s*\{[^}]*flex-direction:\s*column;/);
  assert.match(css, /\.input-turn-controls\s*>\s*\.btn-send,[\s\S]*?width:\s*44px;[\s\S]*?height:\s*44px;/);
  // The model pill may shrink, but not to "q…": it keeps a usable minimum.
  assert.match(css, /\.input-footer-actions \.model-controls\s*>\s*\.model-selector:not\(\.effort-selector\)\s*\{[^}]*flex:\s*1 1 140px;[^}]*max-width:\s*none;/);
  assert.match(css, /\.input-footer-actions\s*>\s*\.model-controls\s*\{[^}]*justify-content:\s*flex-end;/);
  assert.match(css, /\.input-footer \.model-selector-trigger,[\s\S]*?min-height:\s*44px;/);
  assert.match(css, /padding:\s*6px 8px max\(8px, env\(safe-area-inset-bottom\)\);/);
});

test('mobile composer keeps the mode with the switches and gives the model the rest of the send row', () => {
  const chat = readFileSync(join(root, 'src/components/Chat.tsx'), 'utf8');
  const css = readFileSync(join(root, 'src/styles/app.css'), 'utf8');

  // Mode, effort and model do not fit on one row of a phone: the model pill
  // was squeezed down to "q…". The mode shares a row with attach and sync.
  const primary = chat.slice(chat.indexOf('class="input-footer-primary"'), chat.indexOf('class="input-footer-actions"'));
  assert.match(primary, /<ModeSelector/);
  assert.match(css, /\.input-footer-actions\s*>\s*\.model-controls\s*\{[^}]*flex:\s*1;/);
});

test('the app reserves the status bar and the drawer does too', () => {
  const css = readFileSync(join(root, 'src/styles/app.css'), 'utf8');

  // Android draws every app edge-to-edge since API 35, so the window reaches
  // under the status bar; the WebView reports that inset through
  // `env(safe-area-inset-top)`. The notice stack is `position: fixed` on top of
  // that, so the shell reserves its measured height too — otherwise a banner
  // covers the floating menu button and the session list is unreachable.
  assert.match(
    css,
    /\.app\s*\{[^}]*padding-top:\s*calc\(env\(safe-area-inset-top, 0px\) \+ var\(--notice-height, 0px\)\);/,
  );
  // Without border-box that padding would grow the box past 100dvh and the
  // bottom rows would be clipped instead of the content shrinking.
  assert.match(css, /\.app\s*\{[^}]*box-sizing:\s*border-box;/);
  // The drawer is `position: fixed`, so it does not inherit `.app`'s padding and
  // has to reserve the same two things itself.
  assert.match(
    css,
    /\.session-list\s*\{[^}]*padding-top:\s*calc\(env\(safe-area-inset-top, 0px\) \+ var\(--notice-height, 0px\)\);/,
  );
});

test('every mobile collapse rule keeps a held toolbar and an open popup visible', () => {
  const css = readFileSync(join(root, 'src/styles/app.css'), 'utf8');

  // The collapsed toolbar is what swallows a tap on iOS Safari: the field
  // blurs, the toolbar collapses, and the control under the finger becomes
  // display:none before its click is dispatched. Two guards keep it reachable:
  // the hold marker, and an open popup belonging to any toolbar control.
  const collapseRules = css.match(/\.input-box\.can-collapse[^{]*/g) ?? [];
  assert.ok(collapseRules.length > 0, 'the mobile collapse rules exist');
  for (const rule of collapseRules) {
    assert.match(rule, /:not\(\.toolbar-held\)/, `a collapse rule must exclude the held marker: ${rule}`);
    assert.match(
      rule,
      /:not\(:has\(\.model-dropdown, \.attach-popover\)\)/,
      `a collapse rule must exclude an open toolbar popup: ${rule}`,
    );
  }
});

/**
 * The opening tag of every button that carries `btn-send`.
 *
 * The buttons are found with the TypeScript parser rather than with a
 * regular expression: a regex over the source text cannot tell a button's
 * own class from a class mentioned in a string elsewhere, and it cannot see
 * a class written as an expression (`class={ok ? 'btn-send' : 'x'}`) at all
 * — so a button that lost its hold could slip past a regex-based check.
 * The parser sees the real attribute and the real tag it belongs to.
 *
 * A button whose class is not a plain string is reported separately: the
 * check cannot tell whether it carries `btn-send`, so it must be guarded by
 * hand rather than silently skipped.
 */
interface SendButton {
  /** The opening tag's source text. */
  tag: string;
  /** The attributes the tag carries, by name and value. */
  attributes: Map<string, string>;
}

function sendButtons(source: string): { buttons: SendButton[]; undecided: string[] } {
  const file = ts.createSourceFile('Chat.tsx', source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const buttons: SendButton[] = [];
  const undecided: string[] = [];

  const visit = (node: ts.Node) => {
    if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
      const classAttribute = node.attributes.properties.find(
        property => ts.isJsxAttribute(property) && property.name.text === 'class',
      );
      if (classAttribute && ts.isJsxAttribute(classAttribute)) {
        const initializer = classAttribute.initializer;
        if (initializer && ts.isStringLiteral(initializer)) {
          if (initializer.text.split(/\s+/).includes('btn-send')) {
            const attributes = new Map<string, string>();
            for (const property of node.attributes.properties) {
              if (!ts.isJsxAttribute(property)) continue;
              const value = property.initializer;
              attributes.set(
                property.name.text,
                value && ts.isStringLiteral(value) ? value.text : value ? value.getText(file) : '',
              );
            }
            buttons.push({ tag: node.getText(file), attributes });
          }
        } else if (initializer && ts.isJsxExpression(initializer)) {
          // The class is computed, so it cannot be resolved here. A button
          // that might be a send button has to be guarded by hand.
          const text = classAttribute.getText(file);
          if (text.includes('btn-send')) undecided.push(text);
        }
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(file);

  return { buttons, undecided };
}

test('every send button holds the composer open while it is pressed', () => {
  const chat = readFileSync(join(root, 'src/components/Chat.tsx'), 'utf8');

  // The send button is hidden by the collapse rule like the rest of the
  // toolbar, so it needs the same hold the model, mode and attach controls
  // got. Without it the tap blurs the field, the button becomes
  // display:none before its click is dispatched, and the message is silently
  // never sent — the failure is invisible, so it needs a guard of its own.
  const { buttons, undecided } = sendButtons(chat);
  assert.deepEqual(undecided, [], 'no send button hides its class behind an expression');

  // The composer has three send buttons: the one that queues a message while
  // a turn runs, the one that continues a paused turn, and the plain one.
  // The count is checked so that a new send button cannot join the composer
  // without this check looking at it.
  assert.equal(buttons.length, 3, 'the composer has one send button per variant');

  // The variants are told apart by what they do — one continues a turn, the
  // other two send a message — so the check does not depend on the wording
  // of a label that translation may change.
  const continuing = buttons.filter(button => button.attributes.get('onClick') === '{continueTurn}');
  const sending = buttons.filter(button => button.attributes.get('onClick') === '{sendMessage}');
  assert.equal(continuing.length, 1, 'exactly one send button continues a turn');
  assert.equal(sending.length, 2, 'the other two send a message');

  // Each button is checked on its own, so one that lost its hold cannot hide
  // behind a sibling that still has one.
  for (const button of buttons) {
    assert.equal(
      button.attributes.get('onPointerDown'),
      '{toolbarHold.onPointerDown}',
      `the send button must hold the composer open while pressed: ${button.tag}`,
    );
    assert.equal(
      button.attributes.get('onPointerUp'),
      '{toolbarHold.onPointerUp}',
      `the send button must release the hold: ${button.tag}`,
    );
    assert.equal(
      button.attributes.get('onPointerCancel'),
      '{toolbarHold.onPointerCancel}',
      `the send button must release the hold when the gesture is cancelled: ${button.tag}`,
    );
  }
});
