// The turn navigation: pointing at a mark previews that turn, as the terminal does.
//   SHOTS=DIR node scripts/turn-nav-e2e.mjs   keeps pictures of it
import assert from 'node:assert/strict';
import { e2eLaunch } from './e2e-launch.mjs';
import { startFixture } from './visual-fixture.mjs';

const now = Date.now();
const day = 86400000;
const tool = id => ({ id, name: 'read_file', arguments: '{"file_path":"src/main.rs"}' });
const turn = (i, at, ask, answer) => [
  { role: 'user', content: ask, source_seq: i * 10 + 1, created_at: at },
  { role: 'assistant', content: '我先看一下相关代码。', tool_calls: [tool(`t${i}`)] },
  { role: 'tool', content: 'fn main() {}', tool_result: { call_id: `t${i}`, success: true, summary: 'fn main() {}' } },
  { role: 'assistant', content: answer, created_at: at + 5000 },
];
const history = Array.from({ length: 24 }, (_, i) => turn(i, now - (24 - i) * 60000 - (i < 12 ? 2 * day : 0),
  i === 23 ? '把导航卡片的样式改好，' + '标题很长也只占一行，'.repeat(8) : `第 ${i + 1} 个问题：订单接口怎么分页`,
  `## 结论 ${i + 1}\n\n二进制已经**重建重装**，原因是工具调用由会话内的常驻进程执行，覆盖磁盘上的文件不会改变正在运行的 \`进程\`。\n\n- 重启后生效\n- 已补测试\n\n${'后面的说明。'.repeat(60)}`)).flat();
history.push({ role: 'user', content: '还没有回答的问题', source_seq: 999, created_at: now });

const fixture = await startFixture({ history });
const browser = await e2eLaunch({ executablePath: process.env.CONTEXT_BROWSER, headless: true });
const errors = [];
const box = locator => locator.boundingBox();
const two = n => String(n).padStart(2, '0');
const clock = at => { const d = new Date(at); return `${two(d.getHours())}:${two(d.getMinutes())}`; };
const open = async (width, height, theme = 'light', extra = {}, rail = true) => {
  const context = await browser.newContext({ viewport: { width, height }, ...extra });
  await context.addInitScript(t => {
    localStorage.setItem('atomcode.lang', 'zh'); localStorage.setItem('atomcode.onboarding.done', '1');
    localStorage.setItem('atomcode.theme', t);
  }, theme);
  const page = await context.newPage();
  page.setDefaultTimeout(6000);
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${fixture.url}/?sync=1&session=s1`);
  if (rail) await page.locator('.turn-nav-node.is-active').waitFor();
  return page;
};
try {
  for (const [width, height, theme] of [[1440, 900, 'light'], [1440, 900, 'dark'], [900, 420, 'light']]) {
    const page = await open(width, height, theme);
    const at = `${width}x${height} ${theme}`;
    const card = page.locator('.turn-nav-card');
    const nodes = page.locator('.turn-nav-node');
    const rail = await box(page.locator('.turn-nav-rail'));
    assert.equal(await card.count(), 0, `${at}: nothing is shown until a mark is pointed at`);

    // The list opens at the current turn, with the last mark at its end.
    const last = page.locator('[data-turn-index="24"]');
    await last.hover();
    assert.equal(await card.locator('p').innerText(), '暂无文字回复');
    const asked = page.locator('[data-turn-index="23"]');
    await asked.hover();
    assert.equal(await card.locator('time').innerText(), clock(now - 60000), `${at}: today needs no date`);
    const reply = await card.locator('p').innerText();
    assert(reply.startsWith('结论 24\n二进制已经重建重装，'), `${at}: ${reply}`);
    assert(!reply.includes('我先看一下'), `${at}: the last reply is previewed, not the first`);
    assert((await box(card.locator('strong'))).height < 30, `${at}: a long title takes one row`);
    // Marks grow towards the pointer and shrink again away from it.
    await page.waitForFunction(() => document.querySelector('[data-turn-index="23"] .turn-nav-mark').getBoundingClientRect().width === 24);
    const widths = await page.evaluate(() => [23, 22, 21, 20].map(i => document.querySelector(`[data-turn-index="${i}"] .turn-nav-mark`).getBoundingClientRect()).map(r => [r.width, r.right]));
    assert.deepEqual(widths.map(w => w[0]), [24, 21, 18, 14], at);
    assert.equal(new Set(widths.map(w => w[1])).size, 1, `${at}: marks hang from one edge`);
    if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/nav-${width}-${theme}.png` });

    // At every mark in view the card is whole, clear of the rail, and beside its mark.
    const view = await box(page.locator('.turn-nav-list'));
    for (const node of await nodes.all()) {
      const mark = await box(node);
      const middle = mark.y + mark.height / 2;
      if (middle < view.y + 2 || middle > view.y + view.height - 2) continue;
      await page.mouse.move(mark.x + mark.width / 2, middle);
      const shown = await box(card);
      assert(shown.x >= 0 && shown.y >= 0 && shown.y + shown.height <= height, `${at}: the card is cut off`);
      assert(shown.x + shown.width <= rail.x, `${at}: the card covers the rail`);
      assert(shown.y <= middle && shown.y + shown.height >= middle, `${at}: the card is away from its mark`);
      assert.equal(await node.getAttribute('title'), null, `${at}: the browser's own tooltip would cover the card`);
    }
    await page.mouse.move(rail.x - 200, 10);
    await card.waitFor({ state: 'detached' });

    // A turn from another day says which. The keyboard previews as well.
    await asked.hover();
    await page.mouse.wheel(0, -4000);
    await page.waitForFunction(() => document.querySelector('.turn-nav-list').scrollTop === 0);
    const first = page.locator('[data-turn-index="0"]');
    await first.hover();
    const sent = new Date(now - 24 * 60000 - 2 * day);
    assert.equal(await card.locator('time').innerText(), `${two(sent.getMonth() + 1)}-${two(sent.getDate())} ${clock(sent)}`);
    // Going to a turn puts the card away: it would cover what was asked for.
    await first.click();
    await card.waitFor({ state: 'detached' });
    await page.waitForFunction(() => document.querySelector('[data-turn-index="0"]')?.classList.contains('is-active'));
    await page.mouse.move(rail.x - 200, 10);
    await page.keyboard.press('ArrowDown');
    await card.getByText('第 2 个问题').waitFor();
    // Opened, the list says it all itself.
    await page.locator('.turn-nav-toggle').click();
    await first.hover();
    assert.equal(await card.count(), 0, at);
    if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/nav-open-${width}-${theme}.png` });
    await page.context().close();
  }
  // In a short window the placeholder already scrolls. The conversation takes the
  // composer's room and more text lands before the browser reports where it is:
  // nobody scrolled, so the newest text stays in view. Scrolling up still counts.
  for (const [width, height] of [[900, 420], [390, 560]]) {
    const page = await open(width, height, 'light', {}, width > 768);
    const gap = () => page.evaluate(() => { const el = document.querySelector('.messages-container'); return Math.round(el.scrollHeight - el.scrollTop - el.clientHeight); });
    const settle = () => page.evaluate(() => new Promise(done => { let n = 6; const next = () => n-- ? requestAnimationFrame(next) : done(); next(); }));
    const grow = up => page.evaluate(by => {
      const el = document.querySelector('.messages-container');
      el.style.marginBottom = '';
      const moved = el.scrollTop; // The browser has settled the bottom by now.
      if (by) el.scrollTop = moved - by;
      const more = document.createElement('div'); more.style.height = '1500px';
      el.querySelector('.timeline-inner').append(more);
      return moved;
    }, up);
    const shrink = async () => { await page.evaluate(() => { document.querySelector('.messages-container').style.marginBottom = '60px'; }); await settle(); };
    await page.waitForFunction(() => { const el = document.querySelector('.messages-container'); return el.scrollHeight > 1000 && el.scrollHeight - el.scrollTop - el.clientHeight <= 2; });
    await shrink();
    await grow(0); await settle();
    assert(await gap() <= 2, `${width}x${height}: the newest text is followed, ${await gap()}px away`);
    await shrink();
    await grow(100); await settle();
    assert(await gap() > 1000, `${width}x${height}: scrolling up lets go of it`);
    await page.context().close();
  }
  // A finger has no hover: a tap only goes to the turn.
  const touch = await open(1024, 768, 'light', { hasTouch: true });
  await touch.locator('[data-turn-index="23"]').tap();
  await touch.waitForTimeout(150);
  assert.equal(await touch.locator('.turn-nav-card').count(), 0);
  assert.deepEqual(errors, []);
  console.log('turn navigation preview: ok');
} finally {
  await browser.close();
  fixture.close();
}
