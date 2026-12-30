// The built page with a synthetic host: logo, the skills and MCP pages, and the session panel.
import assert from 'node:assert/strict';
import { e2eLaunch } from './e2e-launch.mjs';
import { startFixture } from './visual-fixture.mjs';

const fixture = await startFixture({ team: [{ id: 's1~scout', name: 'scout', role: 'explore', activity: 'open' }] });
const browser = await e2eLaunch({ executablePath: process.env.CONTEXT_BROWSER, headless: true });
const errors = [];
const open = async (width, height = 900) => {
  const context = await browser.newContext({ viewport: { width, height } });
  await context.addInitScript(() => {
    localStorage.setItem('atomcode.lang', 'zh');
    localStorage.setItem('atomcode.onboarding.done', '1');
  });
  const page = await context.newPage();
  page.setDefaultTimeout(6000);
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${fixture.url}/?sync=1&session=s1`);
  await page.getByText('注册页也顺便检查一下').first().waitFor();
  return page;
};
const box = locator => locator.boundingBox();
const apart = (a, b) => a.x + a.width <= b.x + 1 || b.x + b.width <= a.x + 1;
try {
  const page = await open(1440);
  const composer = page.locator('.message-input');
  const panel = page.locator('.session-info');
  const toggle = page.locator('.session-info-toggle');
  assert.equal(await page.locator('.sidebar-brand .brand-mark').count(), 1);

  // A page covers the conversation without ending it: the draft and stream survive.
  await composer.fill('还没发出去的草稿');
  await page.locator('.sidebar-action').filter({ hasText: '技能' }).click();
  assert.equal(await page.locator('.sidebar-action[aria-current="page"]').innerText().then(text => text.includes('技能')), true);
  assert.equal(await composer.isVisible(), false);
  fixture.emit({ type: 'user', text: '页面打开时到达的消息' });
  await page.getByLabel('搜索技能').fill('notes');
  assert.equal(await page.locator('.skill-row').count(), 1);
  // In a long list a plugin's skills wait behind its name; a search looks into all.
  await page.getByLabel('搜索技能').fill('');
  assert.equal(await page.locator('.skill-row').count(), 2);
  await page.locator('.skill-group-head').filter({ hasText: 'npu-model-kit' }).click();
  assert.equal(await page.locator('.skill-row').count(), 14);
  await page.keyboard.press('Escape');
  await page.getByText('页面打开时到达的消息').first().waitFor();
  assert.equal(await composer.inputValue(), '还没发出去的草稿');
  await composer.fill('');
  await page.locator('.sidebar-action').filter({ hasText: '技能' }).click();
  await page.locator('.skill-row').filter({ hasText: 'review' }).click();
  await page.waitForFunction(() => document.querySelector('.message-input')?.value === '/review ');
  await composer.fill('');

  // Automations are a page like the others, but never drop an unsaved draft.
  const automation = page.locator('.sidebar-action').filter({ hasText: '自动化任务' });
  await automation.click();
  assert.equal(await automation.getAttribute('aria-current'), 'page');
  await page.locator('.automation-card-heading').filter({ hasText: '每日依赖检查' }).click();
  await page.locator('.automation-editor textarea').fill('改了一半的指令');
  for (const leave of [
    () => page.locator('.sidebar-action').filter({ hasText: '技能' }).click(),
    () => page.locator('.session-item.active').getByText('修复登录页').click(),
    () => page.locator('.capability-close').click(),
  ]) {
    await leave();
    await page.locator('.btn').filter({ hasText: '继续编辑' }).click();
    assert.equal(await page.locator('.automation-editor textarea').inputValue(), '改了一半的指令');
  }
  await page.locator('.sidebar-action').filter({ hasText: '技能' }).click();
  await page.locator('.btn').filter({ hasText: '放弃更改' }).click();
  await page.getByLabel('搜索技能').waitFor();
  assert.equal(await page.locator('.automation-body').count(), 0);

  // Settings cover the app; both ways out ask before dropping an edited form.
  await page.locator('.sidebar-settings-btn').first().click();
  await page.locator('.settings-nav').getByRole('button', { name: '模型', exact: true }).click();
  const shell = await box(page.locator('.settings-shell'));
  assert.deepEqual([shell.x, shell.width], [0, 1440]);
  await page.locator('.account-card').filter({ hasText: 'Alibaba' }).getByRole('button', { name: '编辑连接' }).click();
  await page.locator('.inline-editor input').first().fill('改了一半');
  const back = page.getByRole('button', { name: '返回应用' });
  for (const leave of [back, page.locator('.settings-shell .modal-close')]) {
    await leave.click();
    await page.locator('.modal-card-sm .btn').first().click();
    assert.equal(await page.locator('.inline-editor input').first().inputValue(), '改了一半');
  }
  await page.locator('.inline-editor').getByRole('button', { name: '取消' }).click();
  await back.click();
  await page.locator('.settings-shell').waitFor({ state: 'detached' });

  await page.locator('.sidebar-action').filter({ hasText: 'MCP' }).click();
  // The reason is folded away until it is asked for, and then is there in full.
  assert.equal(await page.getByText('401 Unauthorized').isVisible(), false);
  await page.getByText('查看错误详情').click();
  await page.getByText('401 Unauthorized').waitFor();
  await page.getByText('6 个工具').waitFor();
  await page.locator('.session-item.active').getByText('修复登录页').click();
  await page.locator('.capability-page').waitFor({ state: 'detached' });

  // With room beside the conversation it is there from the start, and stays
  // closed once closed. It moves the conversation over instead of covering it.
  await panel.waitFor();
  await toggle.click();
  await page.reload();
  await page.getByText('注册页也顺便检查一下').first().waitFor();
  assert.equal(await toggle.getAttribute('aria-expanded'), 'false');
  await toggle.click();
  await panel.getByText('已用 29.4k，共 128k').waitFor();
  await panel.getByText('fix/login-overflow').waitFor();
  assert(apart(await box(toggle), await box(page.locator('.workbench-toggle'))), 'header buttons overlap');
  assert(apart(await box(page.locator('.input-box')), await box(panel)), 'panel covers the composer');
  assert(apart(await box(page.locator('.turn-nav-rail')), await box(panel)), 'panel covers the turn rail');
  fixture.emit({ type: 'state', running: true });
  fixture.emit({ type: 'tool_start', id: 'todo1', name: 'todowrite', arguments: '{}' });
  fixture.emit({ type: 'tool_args', id: 'todo1', arguments: '{}' });
  const plan = JSON.stringify({ todos: [{ content: '找到原因', status: 'completed' }, { content: '跑完整测试', status: 'in_progress' }] });
  fixture.emit({ type: 'tool_start', id: 'todo2', name: 'todowrite', arguments: plan });
  fixture.emit({ type: 'tool_result', id: 'todo2', name: 'todowrite', success: true, output: 'ok' });
  await panel.getByText('1/2').waitFor();
  const tasks = page.locator('.todo-progress-panel');
  await tasks.getByText('跑完整测试').waitFor();
  assert.equal(await panel.getByText('跑完整测试').count(), 0, 'the list is shown once, above the composer');
  assert((await box(tasks)).y + (await box(tasks)).height <= (await box(page.locator('.input-box'))).y, 'tasks stay above the composer');
  await toggle.click();
  await panel.waitFor({ state: 'detached' });
  assert(await tasks.isVisible(), 'closing the panel leaves the tasks where they were');
  await toggle.click();
  await page.reload();
  await panel.waitFor();
  // Opening the workspace takes the room: it steps aside and comes back.
  await page.locator('.workbench-toggle').click();
  await panel.waitFor({ state: 'detached' });
  await page.locator('.workbench header').getByRole('button').last().click();
  await panel.waitFor();
  await panel.getByRole('button', { name: /scout/ }).click();
  await page.getByRole('complementary', { name: 'scout' }).getByText('其他页面没有写死的宽度。').waitFor();
  await page.close();

  // An undo is not a run, and still leaves less in the context.
  {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    await context.addInitScript(() => { localStorage.setItem('atomcode.lang', 'zh'); localStorage.setItem('atomcode.onboarding.done', '1'); });
    const alone = await context.newPage();
    alone.on('pageerror', error => errors.push(error.message));
    let used = 31400;
    await alone.route('**/command', route => {
      const undo = route.request().postDataJSON().command === 'undo';
      if (undo) used = 24000;
      return route.fulfill({ json: undo ? { kind: 'undo', undone: 1 }
        : { kind: 'context', used_tokens: used, total_messages: 9, ctx_window: 128000, utilization: used / 128000, ctx_name: 'm' } });
    });
    await alone.goto(`${fixture.url}/?session=s1`);
    await alone.locator('.session-info').getByText('已用 31.4k，共 128k').waitFor();
    await alone.locator('.message-input').fill('/undo ');
    await alone.keyboard.press('Enter');
    await alone.locator('.session-info').getByText('已用 24k，共 128k').waitFor();
    await context.close();
  }

  // `/undo` in the terminal: a page on the same session follows, and stays live.
  {
    const history = [
      { role: 'user', content: '留下来的问题' }, { role: 'assistant', content: '留下来的回答' },
      { role: 'user', content: '被撤销的问题' }, { role: 'assistant', content: '被撤销的回答' },
    ];
    const shared = await startFixture({ history });
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    await context.addInitScript(() => { localStorage.setItem('atomcode.lang', 'zh'); localStorage.setItem('atomcode.onboarding.done', '1'); });
    const watching = await context.newPage();
    watching.on('pageerror', error => errors.push(error.message));
    let used = 31400;
    await watching.route('**/command', route => route.fulfill({ json:
      { kind: 'context', used_tokens: used, total_messages: 4, ctx_window: 128000, utilization: used / 128000, ctx_name: 'm' } }));
    await watching.goto(`${shared.url}/?sync=1&session=s1`);
    const talk = watching.locator('.messages-container').last();
    await talk.getByText('被撤销的回答').waitFor();
    await watching.locator('.session-info').getByText('已用 31.4k，共 128k').waitFor();
    await watching.locator('.message-input').fill('还没发出去的草稿');
    history.splice(2);
    used = 24000;
    shared.emit({ type: 'history_changed' });
    await talk.getByText('被撤销的回答').waitFor({ state: 'detached' });
    assert.equal(await talk.getByText('被撤销的问题').count(), 0);
    await talk.getByText('留下来的回答').waitFor();
    await watching.locator('.session-info').getByText('已用 24k，共 128k').waitFor();
    assert.equal(await watching.locator('.message-input').inputValue(), '还没发出去的草稿');
    shared.emit({ type: 'user', text: '撤销之后的新问题' });
    await talk.getByText('撤销之后的新问题').waitFor();
    assert.equal(await talk.getByText('撤销之后的新问题').count(), 1, 'one connection is left');
    await context.close();
    await shared.close();
  }

  // A new conversation keeps the composer in the middle, from phones to large screens.
  for (const [width, height] of [[1440, 900], [1024, 700], [390, 844], [390, 560]]) {
    const context = await browser.newContext({ viewport: { width, height } });
    await context.addInitScript(() => { localStorage.setItem('atomcode.lang', 'zh'); localStorage.setItem('atomcode.onboarding.done', '1'); });
    const fresh = await context.newPage();
    fresh.on('pageerror', error => errors.push(error.message));
    await fresh.goto(fixture.url);
    await fresh.locator('.landing-suggestion').first().waitFor();
    const [area, input] = [await box(fresh.locator('.chat-landing')), await box(fresh.locator('.input-box'))];
    assert(Math.abs(input.x + input.width / 2 - area.x - area.width / 2) <= 1, `${width}px: composer is off centre`);
    if (height > 620) assert(Math.abs(input.y + input.height / 2 - area.y - area.height / 2) <= 1, `${width}x${height}: composer is not in the middle`);
    assert((await box(fresh.locator('.landing-inner > .landing-before'))).y >= 0, `${width}x${height}: the top is out of reach`);
    await fresh.locator('.landing-suggestion').nth(1).click();
    await fresh.waitForFunction(() => document.querySelector('.message-input')?.value.includes('这个项目'));
    if (process.env.SHOTS) await fresh.screenshot({ path: `${process.env.SHOTS}/new-${width}x${height}.png` });
    await context.close();
  }

  // The find box and the panel want the same corner: every button of the box
  // stays in reach (a click fails if something covers it), at any width.
  for (const width of [1900, 1440, 1280, 900, 390]) {
    const find = await open(width);
    if (width < 1000) await find.locator('.session-info-toggle').click();
    await find.locator('.session-info').waitFor();
    await find.keyboard.press('Control+f');
    await find.locator('.msg-search-input').fill('注册页');
    await find.waitForFunction(() => /[1-9]/.test(document.querySelector('.msg-search-count')?.textContent ?? ''));
    const at = await box(find.locator('.msg-search-float'));
    assert(at.x >= 0 && at.x + at.width <= width, `${width}px: find box is cut off`);
    if (width >= 1000) assert(apart(at, await box(find.locator('.session-info'))), `${width}px: find box overlaps the panel`);
    if (process.env.SHOTS) await find.screenshot({ path: `${process.env.SHOTS}/find-${width}.png` });
    for (const button of await find.locator('.msg-search-nav').all()) await button.click({ trial: true });
    await find.locator('.msg-search-close').click();
    await find.locator('.msg-search-float').waitFor({ state: 'detached' });
    await find.close();
  }

  // No room beside it: it opens over the chat and leaves with a click outside or Escape.
  for (const width of [900, 390]) {
    const narrow = await open(width);
    const over = narrow.locator('.session-info');
    assert.equal(await over.count(), 0);
    await narrow.locator('.session-info-toggle').click();
    await over.getByText('已用 29.4k').waitFor();
    const at = await box(over);
    assert(at.x >= 0 && at.x + at.width <= width);
    await narrow.locator('.message-input').focus();
    await narrow.keyboard.press('Escape');
    await over.waitFor({ state: 'detached' });
    await narrow.locator('.session-info-toggle').click();
    await over.waitFor();
    await narrow.locator('.message-input').click();
    await over.waitFor({ state: 'detached' });
    assert(apart(await box(narrow.locator('.session-info-toggle')), await box(narrow.locator('.workbench-toggle'))));
    assert(await narrow.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await narrow.close();
  }
  assert.deepEqual(errors, []);
  console.log('Passed: logo, skills and MCP pages over a live conversation, session panel at 1440/900/390px.');
} finally { await browser.close(); fixture.close(); }
