// Invoked by integrations/dsh/verify-web-command.py against its disposable TUI.
import assert from 'node:assert/strict';
import {access, readFile, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';
import { chromium } from 'playwright';

const url = new URL('http://127.0.0.1:' + process.env.TEST_PORT);
url.search = new URLSearchParams({sync: '1', session: process.env.TEST_SESSION, token: process.env.TEST_TOKEN});
const browser = await chromium.launch({
  executablePath: process.env.DSH_BROWSER || (process.platform === 'darwin' ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' : chromium.executablePath()),
});
const page = await browser.newPage();
page.setDefaultTimeout(30000);
try {
  await verify();
} catch (error) {
  // Report the mounted test views to distinguish a missing registration from a
  // failure inside its iframe, without printing the authenticated page URL.
  console.error('Visible fixture text:', (await page.locator('body').innerText({timeout:1000}).catch(()=>'page unavailable')).slice(-1400));
  console.error('Mounted frames:', await page.locator('iframe').evaluateAll(frames => frames.map(f => f.title)).catch(()=>[]));
  const popup = page.frameLocator('iframe[title="Clock overlay"]');
  if (await page.locator('iframe[title="Clock overlay"]').count()) console.error('Command popup:',await popup.locator('body').innerText({timeout:1500}).catch(()=>'closed'));
  throw error;
} finally {
  await browser.close();
}

async function verify() {
  page.on('console',msg => { if (msg.type() === 'error' && msg.text().includes('popupSelect')) console.error(msg.text()); });
  page.on('pageerror', e => console.error(e.message));
  await page.addInitScript(() => {
    if (window !== window.top) return;
    localStorage.setItem('atomcode.lang', 'en');
    localStorage.setItem('atomcode.onboarding.done', '1');
  });
  // Exercise both the host popup and the routed iframe without the secure-context UUID API.
  await page.addInitScript(() => Object.defineProperty(crypto, 'randomUUID', {value:undefined}));
  await page.goto(url.href);
  const input = page.locator('.message-input');
  const published = Boolean(process.env.DSH_INSTALLED_PROFILE);
  const approval = page.locator('.interaction-dock-card').filter({hasText:'devkit-result'});
  await (published ? approval : input).waitFor({state:'visible', timeout:45000});
  const discover = async session => {
    const reply = await page.request.get(url.origin + '/plugins/dsh/browser?session=' + encodeURIComponent(session));
    assert.equal(reply.status(), 200, await reply.text());
    return (await reply.json()).modules.map(m => m.name);
  };
  assert.deepEqual(await discover('unrelated-session'), []);
  if (process.env.DSH_TEST_SPLIT_PANEL) {
    await page.setViewportSize({width:1600,height:900});
    const overlay = page.frameLocator('iframe[title="Clock overlay"]');
    await overlay.getByRole('button',{name:'Read floating clock'}).click();
    await overlay.getByText('floating reply',{exact:true}).waitFor();
    const composer = page.frameLocator('iframe[title="Clock input"]');
    const floatOne = composer.getByRole('button',{name:'Float one',exact:true});
    await floatOne.click();
    const first = page.frameLocator('iframe[title="Clock one"]');
    const current = first.locator('output');
    await current.waitFor();
    assert.equal(await current.getAttribute('data-line'),'42');
    const id = await current.getAttribute('data-tab-id');
    await current.evaluate(el => { window.originalOutput = el; });
    assert.equal(await page.getByRole('button',{name:'Close workspace panel'}).count(),0);
    await composer.getByRole('button',{name:'Float two',exact:true}).click();
    const second = page.frameLocator('iframe[title="Clock two"]');
    await second.locator('output').waitFor();
    await floatOne.click();
    await current.filter({hasText:'2'}).waitFor();
    assert.equal(await page.locator('.dsh-panel-frame[data-floating]').count(),2);
    const front = await page.evaluate(() => document.elementFromPoint(300,250)?.getAttribute('title'));
    assert.equal(front,'Clock one');
    await first.getByRole('button',{name:'Reveal docked copy'}).click();
    await page.getByRole('button',{name:'Close workspace panel'}).waitFor();
    await first.locator('output[data-line="19"]').waitFor();
    assert.equal(await current.getAttribute('data-tab-id'),id);
    assert.equal(await page.locator('.dsh-panel-frame[data-floating]').count(),1);
    await floatOne.click();
    await current.filter({hasText:'4'}).waitFor();
    assert.ok(await current.evaluate(el => window.originalOutput === el));
    assert.equal(await current.getAttribute('data-tab-id'),id);
    await composer.getByRole('button',{name:'Copy one into dock'}).click();
    const dockCopy = page.frameLocator('.dsh-panel-frame:not([data-floating]) iframe[title="Clock one"]');
    const floatCopy = page.frameLocator('.dsh-panel-frame[data-floating] iframe[title="Clock one"]');
    const copyId = await dockCopy.locator('output[data-line="51"]').getAttribute('data-tab-id');
    assert.notEqual(copyId,id);
    await floatOne.click();
    await floatCopy.locator('output').filter({hasText:'5'}).waitFor();
    await floatCopy.getByRole('button',{name:'Reveal docked copy'}).click();
    assert.equal(await dockCopy.locator('output[data-line="19"]').getAttribute('data-tab-id'),copyId);
    assert.equal(await floatCopy.locator('output').getAttribute('data-tab-id'),id);
    await dockCopy.getByRole('button',{name:'Close resource'}).click();
    await floatCopy.getByRole('button',{name:'Close resource'}).click();
    await second.getByRole('button',{name:'Close resource'}).click();
    await composer.getByRole('button',{name:'Open clock panel'}).click();
    await page.getByRole('button',{name:'Fullscreen workspace',exact:true}).click();
    const clockFrame = page.locator('iframe[title="Clock panel"]');
    const clock = clockFrame.contentFrame();
    const source = await clock.locator('output').getAttribute('data-pane');
    assert.ok(source);
    const sourceTab = await clock.locator('output').getAttribute('data-tab-id');
    await clock.getByRole('button',{name:'Sheet red'}).click();
    const samePaneSheet = page.frameLocator('iframe[title="Clock sheet"]:visible');
    assert.equal(await samePaneSheet.locator('output').getAttribute('data-pane'),source);
    const sheetId = await samePaneSheet.locator('output').getAttribute('data-tab-id');
    const heldDraft = samePaneSheet.getByLabel('Sheet draft');
    await heldDraft.fill('float and dock draft');
    await heldDraft.evaluate(el => { window.originalSheetInput = el; });
    await samePaneSheet.getByRole('button',{name:'Float sheet'}).click();
    const moved = samePaneSheet.locator('output[data-floating="true"]');
    await moved.waitFor();
    const floatId = await moved.getAttribute('data-pane');
    assert.ok(floatId && floatId !== source);
    assert.equal(await moved.getAttribute('data-tab-id'),sheetId);
    assert.equal(await moved.getAttribute('data-live-signal'),'true');
    const windowFrame = page.locator('.dsh-panel-frame[data-floating]:visible');
    assert.deepEqual(await windowFrame.boundingBox(),{x:40,y:70,width:420,height:240});
    const dragControl = async (name,dx,dy) => {
      const bounds = await windowFrame.getByRole('button',{name,exact:true}).boundingBox();
      const x = bounds.x+bounds.width/2, y = bounds.y+bounds.height/2;
      await page.mouse.move(x,y);
      await page.mouse.down();
      await page.mouse.move(x+dx,y+dy,{steps:6});
      await page.mouse.up();
    };
    await dragControl('Move floating pane',60,40);
    await dragControl('Resize floating pane',80,50);
    assert.deepEqual(await windowFrame.boundingBox(),{x:100,y:110,width:500,height:290});
    await windowFrame.getByRole('button',{name:'Resize floating pane'}).press('Shift+ArrowUp');
    assert.equal((await windowFrame.boundingBox()).height,289);
    assert.equal(await heldDraft.inputValue(),'float and dock draft');
    await page.getByRole('button',{name:'Close workspace panel'}).click();
    await samePaneSheet.locator('output[data-expanded="false"][data-floating="true"]').waitFor();
    await samePaneSheet.getByRole('button',{name:'Dock sheet'}).click();
    const docked = samePaneSheet.locator('output[data-expanded="true"][data-floating="false"]');
    await docked.waitFor();
    assert.equal(await docked.getAttribute('data-tab-id'),sheetId);
    assert.equal(await docked.getAttribute('data-live-signal'),'true');
    assert.equal(await docked.getAttribute('data-pane'),source);
    assert.equal(await heldDraft.inputValue(),'float and dock draft');
    assert.ok(await heldDraft.evaluate(el => el === window.originalSheetInput));
    await samePaneSheet.getByRole('button',{name:'Close sheet'}).click();
    // Closing the workspace exits fullscreen, restore it for the split measurements.
    await page.getByRole('button',{name:'Fullscreen workspace',exact:true}).click();
    await clock.locator('output').waitFor({state:'visible'});
    assert.equal(await clock.locator('output').getAttribute('data-tab-id'),sourceTab);
    const splitButton = page.getByRole('button',{name:'Split plugin pane to the right'});
    const guide = page.getByRole('region',{name:'New plugin pane'});
    await splitButton.click();
    await guide.waitFor();
    assert.ok(await guide.evaluate(el => el === document.activeElement));
    await page.keyboard.press('Tab');
    await page.keyboard.press('Enter');
    await guide.waitFor({state:'detached'});
    await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Split plugin pane to the right');
    assert.equal(await clock.locator('output').getAttribute('data-pane'),source);
    await splitButton.click();
    await guide.getByRole('button',{name:'Clock sheet',exact:true}).click();
    const pickedSheet = page.frameLocator('iframe[title="Clock sheet"]:visible');
    const pickedPane = await pickedSheet.locator('output').getAttribute('data-pane');
    assert.ok(pickedPane && pickedPane !== source);
    assert.ok(await clockFrame.isVisible());
    await pickedSheet.getByRole('button',{name:'Close sheet'}).click();
    await guide.waitFor({state:'detached'});
    await clock.getByRole('button',{name:'Open sheet beside clock'}).click();
    const sheetFrame = page.locator('iframe[title="Clock sheet"]:visible');
    const sheet = sheetFrame.contentFrame();
    await sheet.locator('output[data-visible="true"]').filter({hasText:'split sheet'}).waitFor();
    const destination = await sheet.locator('output').getAttribute('data-pane');
    assert.ok(destination);
    assert.notEqual(destination,source,'Opening new content beside a populated pane must give it a distinct pane ID');
    const [left,right] = await Promise.all([clockFrame.boundingBox(),sheetFrame.boundingBox()]);
    assert.ok(left && right && left.width > 0 && left.x + left.width <= right.x + 1 && right.width > 0);
    const firstTab = await sheet.locator('output').getAttribute('data-tab-id');
    const divider = page.getByRole('separator',{name:'Resize plugin panes'});
    const handle = await divider.boundingBox();
    assert.ok(handle);
    const draft = sheet.getByLabel('Sheet draft');
    await draft.fill('keep this draft');
    const x = handle.x + handle.width/2, y = handle.y + handle.height/2;
    await page.mouse.move(x,y);
    await page.mouse.down();
    await page.mouse.move(x+155,y,{steps:8});
    await page.mouse.up();
    const resized = await clockFrame.boundingBox();
    assert.ok(resized && resized.width >= left.width+130 && resized.width <= left.width+180,
      `Dragging the divider by 155px changed the left pane from ${left.width}px to ${resized?.width}px`);
    await divider.focus();
    await divider.press('Home');
    assert.equal(await divider.getAttribute('aria-valuenow'),'20');
    await divider.press('ArrowRight');
    assert.equal(await divider.getAttribute('aria-valuenow'),'25');
    assert.equal(await draft.inputValue(),'keep this draft');
    assert.equal(await sheet.locator('output').getAttribute('data-tab-id'),firstTab);
    await sheet.getByRole('button',{name:'Prefer another pane'}).click();
    await sheet.locator('output').filter({hasText:'another sheet'}).waitFor();
    assert.equal(await sheet.locator('output').getAttribute('data-pane'),destination);
    assert.notEqual(await sheet.locator('output').getAttribute('data-tab-id'),firstTab);
    assert.ok(await clockFrame.isVisible());
    await sheet.getByRole('button',{name:'Close sheet'}).click();
    await sheet.locator('output').filter({hasText:'split sheet'}).waitFor();
    assert.equal(await sheet.locator('output').getAttribute('data-tab-id'),firstTab);
    await sheet.getByRole('button',{name:'Close sheet'}).click();
    await sheetFrame.waitFor({state:'detached'});
    await divider.waitFor({state:'detached'});
    assert.equal(await clock.locator('output').getAttribute('data-pane'),source);
    assert.ok(await clockFrame.isVisible());
    const inspect = clock.getByRole('button',{name:'Inspect shared resource'});
    await inspect.click();
    const resource = page.frameLocator('iframe[title="Clock shared"]').locator('output[data-line="11"]');
    await resource.filter({hasText:'1'}).waitFor();
    assert.equal(await divider.getAttribute('aria-valuenow'),'25');
    const resourceId = await resource.getAttribute('data-tab-id');
    await inspect.click();
    await resource.filter({hasText:'2'}).waitFor();
    assert.equal(await resource.getAttribute('data-tab-id'),resourceId);
    await clock.getByRole('button',{name:'Duplicate shared resource here'}).click();
    const copies = page.locator('iframe[title="Clock shared"]');
    await copies.nth(1).waitFor();
    const bodies = (await copies.all()).map(frame => frame.contentFrame());
    const ids = await Promise.all(bodies.map(body => body.locator('output').getAttribute('data-tab-id')));
    const laterCopy = bodies[ids.findIndex(id => id !== resourceId)];
    await laterCopy.locator('output[data-line="17"]').waitFor();
    await laterCopy.getByRole('button',{name:'Reveal docked copy'}).click();
    await laterCopy.locator('output[data-line="19"]').filter({hasText:'2'}).waitFor();
    await laterCopy.getByRole('button',{name:'Close resource'}).click();
    await copies.nth(1).waitFor({state:'detached'});
    assert.equal(await resource.getAttribute('data-tab-id'),resourceId);
    await clockFrame.waitFor({state:'visible'});
    await clock.getByRole('button',{name:'Close clock panel'}).click();
    await divider.waitFor({state:'detached'});
    const survivingFrame = page.locator('iframe[title="Clock shared"]');
    const before = await survivingFrame.boundingBox();
    assert.ok(before && before.width > right.width);
    assert.equal(await resource.getAttribute('data-tab-id'),resourceId);
    await survivingFrame.contentFrame().getByRole('button',{name:'Open beside resource'}).click();
    await sheet.locator('output').filter({hasText:'beside resource'}).waitFor();
    const newPane = await sheet.locator('output').getAttribute('data-pane');
    assert.ok(newPane && newPane !== source && newPane !== destination);
    const [survivor,newSheet] = await Promise.all([survivingFrame.boundingBox(),sheetFrame.boundingBox()]);
    assert.ok(survivor && newSheet && survivor.x + survivor.width <= newSheet.x + 1);
    assert.equal(await resource.getAttribute('data-tab-id'),resourceId);
    await sheet.getByRole('button',{name:'Close sheet'}).click();
    await divider.waitFor({state:'detached'});
    await page.getByRole('button',{name:'Exit workspace fullscreen',exact:true}).click();
    await page.getByRole('navigation',{name:'Workspace views'}).getByRole('button',{name:'Start',exact:true}).click();
    await page.frameLocator('iframe[title="Clock input"]').getByRole('button',{name:'Open clock panel'}).click();
    await divider.waitFor({state:'visible'});
    assert.equal(await resource.getAttribute('data-tab-id'),resourceId);
    assert.ok(await survivingFrame.isVisible());
    await clock.locator('output').filter({hasText:'composer'}).waitFor({state:'visible'});
    const retiredPane = await clock.locator('output').getAttribute('data-pane');
    await clock.getByRole('button',{name:'Close clock panel'}).click();
    await splitButton.click();
    await guide.getByRole('button',{name:'Clock panel',exact:true}).click();
    await clock.locator('output').waitFor({state:'visible'});
    assert.notEqual(await clock.locator('output').getAttribute('data-pane'),retiredPane);
    assert.equal(await resource.getAttribute('data-tab-id'),resourceId);
    assert.ok(await survivingFrame.isVisible());
    await divider.waitFor({state:'visible'});
    console.log('Manual and preferred splits preserve the source while opening singleton and multiple pages.');
    return;
  }
  if (process.env.DSH_TEST_PARKED_PANEL) {
    const history = await (await page.request.get(url.origin+'/sessions/resolve/'+process.env.DSH_TEST_HISTORY_SESSION)).json();
    assert.ok(history.name && history.id !== process.env.TEST_SESSION);
    await page.frameLocator('iframe[title="Clock input"]').getByRole('button',{name:'Open clock panel'}).click();
    const panel = page.frameLocator('iframe[title="Clock panel"]');
    await panel.getByRole('button',{name:'Sheet blue'}).click();
    const sheet = page.frameLocator('iframe[title="Clock sheet"]');
    const draft = sheet.getByLabel('Sheet draft');
    await draft.fill('retained across sessions');
    const id = await sheet.locator('output').getAttribute('data-tab-id');
    assert.ok(id);
    await input.fill('hold-command-test');
    await input.press('Enter');
    await page.frameLocator('iframe[title="Clock input"]').locator('output[data-running="true"]').waitFor();
    try {
      await page.locator('.session-item-main').filter({hasText:history.name}).click();
      await page.getByRole('button',{name:'Return to running session',exact:true}).waitFor();
      await sheet.locator('output[data-visible="false"]').waitFor({state:'attached'});
      assert.equal(await draft.isVisible(),false);
      const rejection = await draft.evaluate(async () => {
        try { await fetch('/clock/echo',{method:'POST',body:'background',signal:AbortSignal.timeout(2000)}); return 'accepted'; }
        catch (error) { return String(error); }
      });
      assert.match(rejection,/Plugin session is inactive/);
      await page.getByRole('button',{name:'Return to running session',exact:true}).click();
      await sheet.locator('output[data-visible="true"]').waitFor();
      assert.equal(await draft.inputValue(),'retained across sessions');
      assert.equal(await draft.evaluate(async () => (await fetch('/clock/echo',{method:'POST',body:'restored'})).text()),'restored');
      assert.equal(await sheet.locator('output').getAttribute('data-tab-id'),id);
    } finally { await writeFile(join(process.env.TEST_DIR,'provider-release'),'ready'); }
    const owner = process.env.TEST_SESSION;
    const describe = async id => (await page.request.get(url.origin+'/plugins/dsh/browser',{params:{session:id}})).json();
    const generation = (await describe(owner)).generation;
    const running = page.frameLocator('iframe[title="Clock input"]').locator('output');
    await page.frameLocator('iframe[title="Clock input"]').locator('output[data-running="false"]').waitFor();
    const original = await (await page.request.get(url.origin+'/sessions/resolve/'+owner)).json();
    async function switchTo(name) {
      let button = page.locator('.session-item-main').filter({hasText:name});
      for (let attempt=0; attempt<8; attempt++) {
        const [response] = await Promise.all([page.waitForResponse(r => r.url().endsWith('/live/switch_session')),button.click()]);
        const result = await response.json();
        if (result.ok) return;
        assert.ok(result.active_turn || /runtime is busy/i.test(result.error),JSON.stringify(result));
        button = page.getByRole('button',{name:'Retry switch',exact:true});
        await button.waitFor();
        await delay(300);
      }
      throw Error('Native runtime did not release the completed turn');
    }
    await switchTo(history.name);
    const switched = await describe(history.id);
    assert.ok(switched.modules?.some(m => m.name === 'web-clock'),'Destination runtime did not expose web-clock: '+JSON.stringify(switched.modules?.map(m => m.name)));
    await running.filter({hasText:history.id}).waitFor();
    await sheet.locator('output[data-visible="false"]').waitFor({state:'attached'});
    assert.equal(await draft.isVisible(),false);
    await switchTo(original.name);
    await running.filter({hasText:owner}).waitFor();
    const resumed = await describe(owner);
    assert.ok(resumed.modules.some(m => m.name === 'web-clock'));
    if (resumed.generation === generation) {
      await sheet.locator('output[data-visible="true"]').waitFor();
      assert.equal(await draft.inputValue(),'retained across sessions');
      assert.equal(await sheet.locator('output').getAttribute('data-tab-id'),id);
    } else {
      await sheet.locator('output[data-tab-id="'+id+'"]').waitFor({state:'detached'});
    }
    console.log('DSH sheet survived history browsing. Active session switch and return verified, generation '+(resumed.generation === generation ? 'preserved' : 'replaced')+'.');
    return;
  }
  if (process.env.DSH_TEST_CROSS_VIEWER) {
    assert.deepEqual((await discover(process.env.TEST_SESSION)).sort(),['clock-viewer','web-clock']);
    await page.frameLocator('iframe[title="Clock input"]').getByRole('button',{name:'Open clock panel'}).click();
    await page.locator('.workbench').getByRole('button',{name:'Foreign clock viewer',exact:true}).waitFor();
    const source = page.frameLocator('iframe[title="Clock panel"]');
    const originalTab = await source.locator('output').getAttribute('data-tab-id');
    assert.ok(originalTab);
    await source.getByRole('button',{name:'Open foreign clock'}).click();
    const view = page.frameLocator('iframe[title="Foreign report"]').locator('output');
    await view.waitFor({timeout:5000});
    assert.deepEqual(JSON.parse(await view.innerText()),[process.env.TEST_SESSION,'dsh-resource://remote-clock/report',{line:19}]);
    await page.locator('.workbench').getByRole('button',{name:'Clock panel',exact:true}).click();
    assert.notEqual(await source.locator('output').getAttribute('data-tab-id'),originalTab);
    await source.getByRole('button',{name:'Open explicit viewer'}).click();
    assert.deepEqual(JSON.parse(await view.innerText()),[process.env.TEST_SESSION,'dsh-resource://explicit/report',{line:31}]);
    await page.locator('.workbench').getByRole('button',{name:'Clock panel',exact:true}).click();
    await source.getByRole('button',{name:'Open declined clock'}).click();
    const fallback = page.frameLocator('iframe[title="Clock declined"]').locator('output[data-line="23"]');
    assert.equal(await fallback.getAttribute('data-address'),'dsh-resource://remote-clock/declined');
    console.log('Cross-package DSH resource viewer received the session, address and navigation parameters.');
    return;
  }
  assert.deepEqual((await discover(process.env.TEST_SESSION)).sort(), published ? ['dsh-devkit-plugin','dsh-integrations-plugin','web-clock'] : ['web-clock']);
  async function expandProcesses() {
    const folded = page.locator('.turn-process-toggle[aria-expanded="false"]:visible');
    while (await folded.count()) await folded.first().click();
  }
  async function showTurn(prompt) {
    const toggle = page.getByRole('button',{name:'Expand turn navigation'});
    if (await toggle.isVisible()) await toggle.click();
    await page.locator('.turn-nav-node').filter({hasText:prompt}).first().click();
    await page.locator('.user-message-wrapper').filter({hasText:prompt}).first().waitFor();
    const collapse = page.getByRole('button',{name:'Collapse turn navigation'});
    if (await collapse.isVisible()) await collapse.click();
  }
  async function verifyPublishedCard() {
    await showTurn('published-card-fixture');
    const tail = page.frameLocator('iframe[title="dsh-devkit"]').locator('[data-integration-card="published-card-1"]');
    await tail.getByRole('heading',{name:'Project checks'}).first().waitFor();
    await tail.getByText('typecheck',{exact:true}).first().waitFor();
    await expandProcesses();
    const checks = page.frameLocator('iframe[title="checks"]').first();
    const summary = checks.locator('summary').filter({hasText:'Project checks'});
    if (await summary.locator('..').getAttribute('open') === null) await summary.click();
    const result = await checks.locator('details[open] pre').innerText();
    // The published card truncates long tool results for display.
    assert.ok(result.startsWith('args: {"name":"typecheck"}\n\nChecks from ' + process.env.TEST_DIR.slice(0,48)));
  }
  if (published) {
    const overlay = page.locator('iframe[title="Clock overlay"]');
    await overlay.waitFor({state:'attached'});
    assert.equal(await overlay.evaluate(el => getComputedStyle(el).visibility),'hidden');
    // The native TUI submitted the call before this browser attached.
    const response = page.waitForResponse(r => r.url().endsWith('/live/permission') && r.request().method() === 'POST');
    await approval.getByRole('button',{name:'Approve',exact:true}).click();
    assert.equal((await (await response).json()).accepted,true);
    await page.getByText('model finished',{exact:true}).last().waitFor();
    assert.equal(await readFile(join(process.env.TEST_DIR,'devkit-result'),'utf8'),'devkit-recipe');
    assert.match(await readFile(join(process.env.TEST_DIR,'devkit-report'),'utf8'), /1 of 1 passed/);
    if (process.env.DSH_TEST_PUBLISHED_CARD_ONLY === '1') {
      await verifyPublishedCard();
      await page.reload();
      await verifyPublishedCard();
      assert.deepEqual((await discover(process.env.TEST_SESSION)).sort(), ['dsh-devkit-plugin','dsh-integrations-plugin','web-clock']);
      console.log('Published DSH checks card and turn footer rendered before and after reload in the authenticated daemon session.');
      return;
    }
  }
  {
    const endpoint = url.origin + '/live/plugin-commands';
    const sessionId = process.env.TEST_SESSION;
    const catalog = await page.request.get(endpoint, {params:{session_id:sessionId}});
    assert.equal(catalog.status(), 200, await catalog.text());
    const command = (await catalog.json()).find(entry => entry.name === 'web-clock');
    assert.equal(command.definitionId, 'fixture.clock');
    assert.equal(Object.hasOwn(command, 'acceptsAttachments'), false);
    const invoke = (args, session = sessionId) => page.request.post(endpoint, {
      data:{session_id:session, name:command.name, instance:command.instance, receipt:true, args},
    });
    const discovery = await (await page.request.get(url.origin+'/plugins/dsh/browser',{params:{session:sessionId}})).json();
    const binding = {session:sessionId,generation:discovery.generation,packageName:'web-clock',
      digest:discovery.modules.find(m => m.name === 'web-clock').digest};
    const historyUrl = url.origin+'/plugins/dsh/browser/session';
    const readPage = data => page.request.post(historyUrl,{data:{...binding,operation:'page',...data}});
    assert.equal((await readPage({session:'other-session'})).status(),409);
    assert.equal((await readPage({digest:'unapproved'})).status(),409);
    const snapshot = await page.evaluate(async binding => {
      const controller = new AbortController();
      const res = await fetch('/plugins/dsh/browser/session',{method:'POST',headers:{'Content-Type':'application/json'},
        body:JSON.stringify({...binding,operation:'follow'}),signal:AbortSignal.any([controller.signal,AbortSignal.timeout(45000)])});
      if (!res.ok) throw Error('Session follow failed: '+res.status);
      const reader = res.body.pipeThrough(new TextDecoderStream()).getReader();
      let buffer = '';
      async function next() {
        while (!buffer.includes('\n')) {
          const {value,done} = await reader.read();
          if (done) throw Error('Session follow ended');
          buffer += value;
        }
        const cut = buffer.indexOf('\n');
        const row = JSON.parse(buffer.slice(0,cut));
        buffer = buffer.slice(cut+1);
        if (row.error || !row.data) throw Error(row.error || 'Missing history frame');
        return row.data;
      }
      const opening = await next();
      window.nextHistoryCommand = async () => {
        try {
          for (;;) {
            const row = await next();
            if (row.event?.type === 'command/run' && row.event.data.name === 'web-clock') return row.event;
          }
        } finally { controller.abort(); }
      };
      return opening;
    },binding);
    assert.equal(snapshot.type,'snapshot');
    assert.equal(snapshot.header.id,sessionId);
    assert.ok(snapshot.records.some(r => r.event.type === 'user/message'));
    const pageAtOpen = await readPage({throughSeq:snapshot.cursor});
    assert.equal(pageAtOpen.status(),200);
    assert.deepEqual((await pageAtOpen.json()).data.records,snapshot.records);
    const receiptIds = new Set();
    for (const [arg, result] of [['receipt', {kind:'success',text:'clock receipt'}], ['decline', {kind:'error',text:'clock declined'}]]) {
      const response = await invoke(arg);
      assert.equal(response.status(), 200, await response.text());
      const receipt = await response.json();
      assert.deepEqual(receipt.result, result);
      assert.ok(receipt.commandId);
      receiptIds.add(receipt.commandId);
    }
    assert.equal(receiptIds.size, 2);
    const historyCommand = await page.evaluate(() => window.nextHistoryCommand());
    assert.ok(historyCommand.seq > snapshot.cursor);
    assert.ok(receiptIds.has(historyCommand.data.commandId));
    const pluginView = page.frameLocator('iframe[title="Clock choices"]');
    await pluginView.locator('button[data-connected="true"]').waitFor();
    const watching = page.waitForRequest(req => req.url().endsWith('/plugins/dsh/browser/command') &&
      req.postDataJSON()?.action?.method === 'watch' && typeof req.postDataJSON().action.after === 'number');
    await input.fill('/web-');
    await page.locator('.slash-row').filter({hasText:'Web clock fixture'}).waitFor();
    const late = page.locator('.slash-row').filter({hasText:'Late clock command'});
    await watching;
    assert.equal(await late.count(),0);
    assert.equal((await invoke('publish')).status(),200);
    await late.waitFor();
    await pluginView.locator('button[data-late="published"]').waitFor();
    assert.equal((await invoke('withdraw')).status(),200);
    await late.waitFor({state:'detached'});
    await pluginView.locator('button[data-late="withdrawn"]').waitFor();
    await input.fill('');
    let selections = 0;
    let bareHostRuns = 0;
    let popupHistoryReads = 0;
    const countCommand = req => {
      if (req.method() !== 'POST') return;
      if (req.url().endsWith('/plugins/dsh/browser/session')) popupHistoryReads++;
      if (req.url().endsWith('/live/plugin-commands') && req.postDataJSON()?.name === 'web-clock') bareHostRuns++;
      if (!req.url().endsWith('/plugins/dsh/browser/command')) return;
      const action = req.postDataJSON()?.action;
      if (action?.method === 'execute' && action.name === 'web-clock' && action.args.trim() === 'receipt') selections++;
    };
    page.on('request', countCommand);
    const openPicker = async () => {
      await input.fill('/web-clock');
      await page.locator('.slash-row').filter({hasText:'Web clock fixture'}).click();
      await input.press('Enter');
      const option = page.frameLocator('iframe[title="Clock overlay"]').getByText('Choose decorated clock',{exact:true});
      await option.waitFor();
      return option;
    };
    await openPicker();
    await input.fill('replacement draft');
    await page.frameLocator('iframe[title="Clock overlay"]').getByText('Choose decorated clock',{exact:true}).waitFor({state:'detached'});
    assert.equal(await input.inputValue(),'replacement draft');
    assert.equal(selections,0);
    const option = await openPicker();
    await option.click();
    await page.waitForFunction(() => document.querySelector('.message-input').value === '');
    await page.frameLocator('iframe[title="Clock overlay"]').getByText('Choose decorated clock',{exact:true}).waitFor({state:'detached'});
    page.off('request',countCommand);
    assert.equal(selections,1);
    assert.equal(bareHostRuns,0);
    assert.equal(popupHistoryReads,0);
    assert.equal((await invoke('receipt', 'unrelated-session')).status(), 409);
  }
  const frame = page.frameLocator('iframe[title="fixture_ask_permission"]');
  for (const refresh of [false, true]) {
    if (refresh) await page.reload();
    await showTurn('direct-permission-fixture withdraw');
    await expandProcesses();
    const approvalSummary = frame.locator('summary').filter({hasText:'Clock approval'});
    if (await approvalSummary.locator('..').getAttribute('open') === null) await approvalSummary.click();
    const [session, call, result] = JSON.parse(await frame.locator('details[open] pre').innerText());
    assert.equal(session, process.env.TEST_SESSION);
    assert.ok(call.startsWith('direct-approval-'));
    assert.match(JSON.stringify(result), /cancelled/);
    if (published) await verifyPublishedCard();
  }
  const floating = page.frameLocator('iframe[title="Clock overlay"]');
  await floating.getByRole('button',{name:'Read floating clock'}).click();
  await floating.getByText('floating reply',{exact:true}).waitFor();
  await page.waitForFunction(() => getComputedStyle(document.querySelector('iframe[title="Clock overlay"]')).pointerEvents === 'none');
  const choices = page.frameLocator('iframe[title="Clock choices"]');
  const choose = choices.getByRole('button',{name:'Choose clock'});
  await choose.waitFor();
  const bounds = await choose.boundingBox();
  const composer = await page.locator('.input-box:visible').boundingBox();
  assert.ok(bounds.y >= 0 && bounds.y + bounds.height <= composer.y + 1);
  await choose.click();
  await choices.getByText(process.env.TEST_SESSION+' clock receipt',{exact:true}).waitFor();
  const dock = page.frameLocator('iframe[title="Clock input"]').locator('output');
  const expectDraft = (session, text) => dock.filter({hasText:JSON.stringify([session,'plain',text])}).waitFor();
  await input.fill('first clock draft');
  await expectDraft(process.env.TEST_SESSION, 'first clock draft');
  const revision = Number(await dock.getAttribute('data-revision'));
  const pasteImages = () => input.evaluate(el => {
    const transfer = new DataTransfer();
    for (const name of ['one','two']) {
      const bytes = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+cZ+UAAAAASUVORK5CYII='), c => c.charCodeAt(0));
      transfer.items.add(new File([bytes], name+'.png',{type:'image/png'}));
    }
    el.dispatchEvent(new ClipboardEvent('paste',{bubbles:true,clipboardData:transfer}));
  });
  await pasteImages();
  const attachments = page.frameLocator('iframe[title="Clock input"]').locator('output[data-attachments*=","]');
  const ids = JSON.parse(await attachments.getAttribute('data-attachments'));
  assert.equal(ids.length,2);
  assert.ok(ids.every(id => /^[a-f0-9]{32}$/.test(id)));
  assert.notEqual(ids[0],ids[1]);
  assert.equal(Number(await dock.getAttribute('data-revision')),revision);
  await page.locator('.input-thumb-remove').first().click();
  await page.frameLocator('iframe[title="Clock input"]').locator(`output[data-attachments='${JSON.stringify(ids.slice(1))}']`).waitFor();
  await page.locator('.input-thumb-remove').click();
  await page.frameLocator('iframe[title="Clock input"]').locator('output[data-attachments="[]"]').waitFor();
  await input.focus();
  await input.press('End');
  await input.press('!');
  await expectDraft(process.env.TEST_SESSION, 'first clock draft!');
  assert.ok(Number(await dock.getAttribute('data-revision')) > revision);
  await input.fill('');
  await expectDraft(process.env.TEST_SESSION, '');
  await input.fill('/web-image');
  await page.locator('.slash-row').filter({hasText:'Inspect attached images'}).click();
  await pasteImages();
  await attachments.waitFor();
  assert.equal(JSON.parse(await dock.getAttribute('data-claim')).attachments, true);
  await input.press('Enter');
  await page.getByText('Clock received images: 2',{exact:true}).waitFor();
  await expectDraft(process.env.TEST_SESSION, '');

  const mention = '@[同名](atomcode-session:0123456789abcdef/one)';
  await input.fill('🌱 '+mention+' '+mention);
  await expectDraft(process.env.TEST_SESSION,'🌱 '+mention+' '+mention);
  const refs = JSON.parse(await dock.getAttribute('data-references'));
  assert.equal(refs.length,2);
  assert.notEqual(refs[0].occurrenceId,refs[1].occurrenceId);
  assert.deepEqual(refs[1],{occurrenceId:refs[1].occurrenceId,source:'reference',ref:mention,label:'同名',
    appearance:'session',clipboardText:mention,offset:4+mention.length,length:mention.length});
  await page.locator('.session-reference-chip button').first().click();
  await expectDraft(process.env.TEST_SESSION,'🌱  '+mention);
  assert.deepEqual(JSON.parse(await dock.getAttribute('data-references')),[{...refs[1],offset:4}]);
  await input.fill('');
  let acceptMessage;
  const pendingMessage = new Promise(resolve => { acceptMessage = resolve; });
  await page.route('**/live/message', async route => {
    await pendingMessage;
    await route.continue();
  }, {times:1});
  await input.fill('composer receipt probe');
  await input.press('Enter');
  try {
    await dock.filter({hasText:JSON.stringify([process.env.TEST_SESSION,'sending','composer receipt probe'])}).waitFor();
    assert.equal(await dock.getAttribute('data-claim'),'null');
  } finally { acceptMessage(); }
  await expectDraft(process.env.TEST_SESSION,'');
  await page.frameLocator('iframe[title="Clock input"]').getByRole('button',{name:'Open clock panel'}).click();
  const panel = page.frameLocator('iframe[title="Clock panel"]');
  const panelInfo = (fullscreen, count = 0, revision = 1) => JSON.stringify([process.env.TEST_SESSION,'clock-panel','sidebar://clock-panel',true,fullscreen,count,revision,{source:revision === 1 ? 'composer' : 'panel'}]);
  await panel.locator('output').filter({hasText:panelInfo(false)}).waitFor();
  await panel.getByRole('button',{name:'Navigate from panel'}).click();
  await panel.locator('output').filter({hasText:panelInfo(false,0,2)}).waitFor();
  assert.equal(await page.locator('iframe[title="Clock panel"]').count(),1);
  await page.getByRole('button',{name:'Close workspace panel'}).click();
  await page.locator('iframe[title="Clock panel"]').waitFor({state:'detached'});
  await page.getByRole('button',{name:'Workspace',exact:true}).click();
  await panel.locator('output').filter({hasText:panelInfo(false,0,2)}).waitFor();
  await page.getByRole('button',{name:'Fullscreen workspace',exact:true}).click();
  await panel.locator('output').filter({hasText:panelInfo(true,0,2)}).waitFor();
  await page.getByTitle('Refresh panel',{exact:true}).click();
  await panel.locator('output').filter({hasText:panelInfo(true,1,2)}).waitFor();
  await panel.getByRole('button',{name:'Run scoped command'}).click();
  const outcome = panel.locator('button[data-command-outcome]:not([data-command-outcome="Run scoped command"])');
  assert.equal(await outcome.textContent(), 'clock receipt');
  await panel.getByRole('button',{name:'Read clock route'}).click();
  await panel.getByRole('button',{name:'201 字节'}).waitFor();
  await panel.getByRole('button',{name:'Close clock panel'}).click();
  await page.locator('iframe[title="Clock panel"]').waitFor({state:'detached'});
  await page.locator('.workbench').getByRole('button',{name:'Clock panel',exact:true}).click();
  const freshPanel = [process.env.TEST_SESSION,'clock-panel','sidebar://clock-panel',true,true,0,0,null];
  await panel.locator('output').filter({hasText:JSON.stringify(freshPanel)}).waitFor();
  const originalTab = await panel.locator('output').getAttribute('data-tab-id');
  const details = page.frameLocator('iframe[title="Clock details"]').locator('output');
  await panel.getByRole('button',{name:'Replace with details'}).click();
  await details.filter({hasText:'1'}).waitFor();
  const detailsId = await details.getAttribute('data-tab-id');
  const clockTab = page.locator('.workbench').getByRole('button',{name:'Clock panel',exact:true});
  await clockTab.click();
  const replacementTab = await panel.locator('output').getAttribute('data-tab-id');
  assert.ok(originalTab && replacementTab && originalTab !== replacementTab);
  await panel.getByRole('button',{name:'Replace with details'}).click();
  await details.filter({hasText:'2'}).waitFor();
  assert.equal(await details.getAttribute('data-tab-id'),detailsId);
  await clockTab.click();
  assert.equal(await panel.locator('output').getAttribute('data-tab-id'),replacementTab);
  await panel.getByRole('button',{name:'Check refused addresses'}).click();
  await panel.getByRole('button',{name:'All refused'}).waitFor();
  const sheets = [];
  for (const label of ['red','blue']) {
    await panel.getByRole('button',{name:'Sheet '+label}).click();
    const sheet = page.frameLocator('iframe[title="Clock sheet"]:visible').locator('output').filter({hasText:label});
    await sheet.waitFor();
    const address = await sheet.getAttribute('data-address');
    assert.match(address,/^sidebar:\/\/clock-sheet\/[a-f0-9-]{36}$/i);
    await page.frameLocator('iframe[title="Clock sheet"]:visible').getByLabel('Sheet draft').fill(label+' draft');
    sheets.push([address,await sheet.getAttribute('data-tab-id')]);
    await clockTab.click();
  }
  assert.equal(await page.locator('iframe[title="Clock sheet"]:not(:visible)').count(),2);
  for (const iframe of await page.locator('iframe[title="Clock sheet"]').all())
    await iframe.contentFrame().locator('output[data-visible="false"]').waitFor({state:'attached'});
  assert.notEqual(sheets[0][0],sheets[1][0]);
  assert.notEqual(sheets[0][1],sheets[1][1]);
  await page.locator('.workbench').getByRole('button',{name:'+ Clock sheet',exact:true}).click();
  const manualSheet = page.frameLocator('iframe[title="Clock sheet"]:visible').locator('output');
  const manualAddress = await manualSheet.getAttribute('data-address');
  assert.match(manualAddress,/^sidebar:\/\/clock-sheet\/[a-f0-9-]{36}$/i);
  assert.ok(sheets.every(([address]) => address !== manualAddress));
  const sheetTabs = page.locator('.workbench').getByRole('button',{name:'Clock sheet',exact:true});
  assert.equal(await sheetTabs.count(),3);
  await sheetTabs.first().click();
  await manualSheet.filter({hasText:'red'}).waitFor();
  assert.equal(await manualSheet.getAttribute('data-address'),sheets[0][0]);
  assert.equal(await page.frameLocator('iframe[title="Clock sheet"]:visible').getByLabel('Sheet draft').inputValue(),'red draft');
  await page.getByRole('button',{name:'Close workspace panel'}).click();
  for (const sheet of await page.locator('iframe[title="Clock sheet"]').all())
    await sheet.contentFrame().locator('output[data-visible="false"][data-expanded="false"]').waitFor({state:'attached'});
  assert.equal(await page.locator('iframe[title="Clock sheet"]').count(),3);
  await page.getByRole('button',{name:'Workspace',exact:true}).click();
  await manualSheet.filter({hasText:'red'}).waitFor();
  assert.equal(await manualSheet.getAttribute('data-address'),sheets[0][0]);
  assert.equal(await page.frameLocator('iframe[title="Clock sheet"]:visible').getByLabel('Sheet draft').inputValue(),'red draft');
  await page.getByTitle('Refresh panel',{exact:true}).click();
  await page.frameLocator('iframe[title="Clock sheet"]:visible').locator('output[data-refreshes="1"]').waitFor();
  for (const sheet of await page.locator('iframe[title="Clock sheet"]:not(:visible)').all())
    assert.equal(await sheet.contentFrame().locator('output').getAttribute('data-refreshes'),'0');
  await page.frameLocator('iframe[title="Clock sheet"]:visible').getByRole('button',{name:'Close sheet'}).click();
  await sheetTabs.nth(2).waitFor({state:'detached'});
  assert.equal(await page.locator('iframe[title="Clock sheet"]').count(),2);
  await page.getByRole('navigation',{name:'Workspace views'}).getByRole('button',{name:'Start',exact:true}).click();
  // A terminal can be allocated while a retained plugin keeps the collapsed
  // workbench mounted. Deliver that allocation after closing and reopening.
  let holdTerminal, reportTerminal;
  const heldTerminal = new Promise(resolve => { holdTerminal = resolve; });
  const allocatedTerminal = new Promise(resolve => { reportTerminal = resolve; });
  await page.route('**/workbench/terminals',async route => {
    const response = await route.fetch();
    reportTerminal({status:response.status(),body:await response.json()});
    await heldTerminal;
    await route.fulfill({response});
  },{times:1});
  const newTerminal = page.locator('.workbench-home-options').getByRole('button',{name:'New terminal'});
  await newTerminal.click();
  const terminal = await allocatedTerminal;
  const terminalUrl = '/workbench/terminals/'+terminal.body.id;
  const retiredTerminal = page.waitForResponse(r => new URL(r.url()).pathname === terminalUrl && r.request().method() === 'DELETE');
  try {
    assert.ok(terminal.status >= 200 && terminal.status < 300 && terminal.body.id);
    await page.getByRole('button',{name:'Close workspace panel'}).click();
    await page.getByRole('button',{name:'Workspace',exact:true}).click();
    await sheetTabs.first().click();
  } finally { holdTerminal(); }
  const retired = await retiredTerminal;
  assert.ok(retired.ok(),await retired.text());
  const gone = await page.request.get(url.origin+terminalUrl,{params:{session_id:process.env.TEST_SESSION}});
  assert.equal(gone.status(),404);
  const blueSheet = page.frameLocator('iframe[title="Clock sheet"]:visible');
  assert.equal(await blueSheet.getByLabel('Sheet draft').inputValue(),'blue draft');
  await clockTab.click();
  const resources = new Map();
  for (const [item,revision] of [['first',1],['second',1],['first',2],['copy',1]]) {
    const address = item === 'copy' ? 'first' : item;
    await panel.getByRole('button',{name:'Resource '+item}).click();
    const body = page.frameLocator('iframe[title="Clock '+address+'"]').locator('output[data-line="7"]');
    await body.filter({hasText:String(revision)}).waitFor();
    assert.equal(await body.getAttribute('data-address'),'dsh-resource://clock/'+address);
    const id = await body.getAttribute('data-tab-id');
    assert.ok(id);
    if (resources.has(item)) assert.equal(resources.get(item),id);
    else assert.ok(!Array.from(resources.values()).includes(id));
    resources.set(item,id);
    await clockTab.click();
  }
  await page.getByRole('button',{name:'Close workspace panel'}).click();
  if (published) {
    await page.locator('.sidebar-settings-btn:visible, .rail-btn-settings:visible').first().click();
    await page.getByRole('button', {name:'DSH plugins', exact:true}).click();
    const devkit = page.locator('section').filter({has:page.getByText('dsh-devkit-plugin',{exact:true})});
    await devkit.getByText('Features and runtime status',{exact:true}).click();
    await devkit.getByText('Tool cards: checks', {exact:true}).waitFor();
    await devkit.getByText('Turn footer: dsh-devkit', {exact:true}).waitFor();
    const integrationsPackage = page.locator('section').filter({has:page.getByText('dsh-integrations-plugin',{exact:true})});
    await integrationsPackage.getByRole('button',{name:'Plugin settings',exact:true}).click();
    const integrations = page.frameLocator('iframe[title="Integrations"]');
    await integrations.getByRole('heading', {name:'Integrations',exact:true}).waitFor();
    await integrations.getByRole('button',{name:'Check clock',exact:true}).click();
    await integrations.getByRole('button',{name:'Clock checked',exact:true}).waitFor();
    const clock = page.locator('section').filter({has:page.getByText('web-clock',{exact:true})});
    await clock.getByText('Features and runtime status',{exact:true}).click();
    await clock.getByText('Above the input: Clock input',{exact:true}).waitFor();
    async function changeTrust(label) {
      const response = page.waitForResponse(r => r.url().endsWith('/plugins/dsh') && r.request().method() === 'POST');
      await clock.getByRole('button',{name:label,exact:true}).click();
      const result = await response;
      assert.equal(result.status(),204,await result.text());
    }
    const snapshot = await (await page.request.get(url.origin + '/plugins/dsh/browser?session='+encodeURIComponent(process.env.TEST_SESSION))).json();
    const oldBinding = {session:process.env.TEST_SESSION,generation:snapshot.generation,packageName:'web-clock',
      digest:snapshot.modules.find(m => m.name === 'web-clock').digest,path:'/clock/events',method:'GET'};
    // Hold the real daemon response open as the sidecar loses its profile lease.
    await page.evaluate(async binding => {
      const reply = await fetch('/plugins/dsh/browser/exchange', {method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(binding)});
      if (!reply.ok) throw Error('Open stream: '+reply.status);
      const reader = reply.body.pipeThrough(new TextDecoderStream()).getReader();
      let frames = '';
      while (!frames.includes('"data"')) {
        const next = await reader.read();
        if (next.done) throw Error('Stream ended before data');
        frames += next.value;
      }
      window.retiredRoute = (async () => {
        for (;;) {
          const next = await reader.read();
          if (next.done) return frames;
          frames += next.value;
        }
      })();
    },oldBinding);
    await clock.getByText('Manage',{exact:true}).click();
    await changeTrust('Revoke trust');
    assert.match(await page.evaluate(() => window.retiredRoute), /"error"/);

    await page.locator('iframe[title="Clock overlay"]').waitFor({state:'detached'});
    await page.locator('iframe[title="Clock input"]').waitFor({state:'detached'});
    assert.deepEqual((await discover(process.env.TEST_SESSION)).sort(),['dsh-devkit-plugin','dsh-integrations-plugin']);
    await integrations.getByText('No integration is installed.',{exact:false}).waitFor();
    assert.equal(await integrations.getByRole('button',{name:'Check clock'}).count(),0);
    await changeTrust('Trust this version');
    const stale = await page.request.post(url.origin+'/plugins/dsh/browser/exchange',{data:oldBinding});
    assert.equal(stale.status(),409);
    const {session,generation,packageName,digest} = oldBinding;
    const retiredPage = await page.request.post(url.origin+'/plugins/dsh/browser/session',{
      data:{session,generation,packageName,digest,operation:'page'},
    });
    assert.equal(retiredPage.status(),409);
    const retired = await page.request.post(url.origin+'/plugins/dsh/browser/command',{
      data:{session,generation,packageName,digest,action:{method:'list'}},
    });
    assert.equal(retired.status(),409);
    await integrations.getByRole('button',{name:'Check clock',exact:true}).click();
    await integrations.getByRole('button',{name:'Clock checked',exact:true}).waitFor();
    await page.frameLocator('iframe[title="Clock settings"]').getByRole('button', {name:'Close clock settings'}).click();
    await page.locator('.modal-close').waitFor({state:'detached'});
  }
  await input.focus();
  await page.keyboard.type('/web-clock');
  await page.locator('.slash-row').filter({hasText: 'Web clock fixture'}).click();
  await input.fill('/web-clock browser');
  const expectClaim = async (session, text) => {
    await dock.filter({hasText:JSON.stringify([session,'claimed',text])}).waitFor();
    assert.deepEqual(JSON.parse(await dock.getAttribute('data-claim')),
      {name:'web-clock',token:'/web-clock ',attachments:false});
  };
  await expectClaim(process.env.TEST_SESSION,'/web-clock browser');
  let releaseCommand;
  const waiting = new Promise(resolve => { releaseCommand = resolve; });
  await page.route('**/live/plugin-commands', async route => {
    await waiting;
    await route.continue();
  }, {times:1});
  await input.press('Enter');
  try {
    await dock.filter({hasText:JSON.stringify([process.env.TEST_SESSION,'submitting','/web-clock browser'])}).waitFor();
    await input.fill('next draft during command');
    await expectDraft(process.env.TEST_SESSION,'next draft during command');
    assert.equal(await dock.getAttribute('data-claim'),'null');
  } finally { releaseCommand(); }
  await page.getByText('clock-result browser', {exact: true}).waitFor();
  assert.equal(await input.inputValue(),'next draft during command');
  const bootstrap = await page.request.post(url.origin + '/chat', {
    data: {message:'bootstrap standalone', working_dir:process.env.TEST_DIR},
  });
  assert.equal(bootstrap.status(), 200);
  const events = (await bootstrap.text()).split('\n').filter(l => l.startsWith('data:'))
    .map(l => JSON.parse(l.slice(5)));
  const session = events.find(e => e.type === 'session_assigned').session_id;
  assert.notEqual(session, process.env.TEST_SESSION);
  url.search = new URLSearchParams({sync:'0', session});
  await page.goto(url.href);
  await page.getByText('bootstrap standalone', {exact:true}).last().waitFor();
  const requests = () => readFile(join(process.env.TEST_DIR, "provider-calls"), "utf8");
  const beforeMenu = await requests();
  // Hold a successful allocation in transit while its composer closes and reopens.
  let allocated, releaseAllocation;
  const allocation = new Promise(resolve => { allocated = resolve; });
  const holdAllocation = new Promise(resolve => { releaseAllocation = resolve; });
  await page.route('**/chat/plugin-command-menu', async route => {
    const response = await route.fetch();
    allocated({request:route.request(), body:await response.json()});
    await holdAllocation;
    await route.fulfill({response});
  },{times:1});
  await input.fill('/');
  await page.locator('.slash-popover').waitFor();
  const previous = await allocation;
  assert.ok(previous.body.menu_id);
  await input.fill('another draft');
  await page.locator('.slash-popover').waitFor({state:'detached'});
  const opened = page.waitForResponse(r => r.url().endsWith('/chat/plugin-command-menu') &&
    r.request().method() === 'POST' && r.request() !== previous.request);
  const released = page.waitForResponse(r => r.request().method() === 'DELETE' &&
    r.url().endsWith('/chat/plugin-command-menu') && r.request().postDataJSON()?.menu_id === previous.body.menu_id);
  const refreshed = page.waitForResponse(response => {
    const request = new URL(response.url());
    return request.pathname === '/live/plugin-commands' && request.searchParams.has('menu_id');
  });
  await input.fill('/web-clock');
  releaseAllocation();
  assert.equal((await released).status(),204);
  const catalog = await opened;
  assert.equal(catalog.status(), 200, await catalog.text());
  const {menu_id:menuId} = await catalog.json();
  assert.notEqual(menuId,previous.body.menu_id);
  const firstRefresh = await refreshed;
  assert.equal(new URL(firstRefresh.url()).searchParams.get('menu_id'),menuId);
  assert.equal(firstRefresh.status(),200);
  const readMenu = (session_id, target='chat') => page.request.get(url.origin + '/live/plugin-commands', {params:{session_id,target,menu_id:menuId}});
  const catalogReply = await readMenu(session);
  assert.equal(catalogReply.status(),200);
  assert.ok((await catalogReply.json()).some(command => command.name === 'web-clock'));
  assert.equal((await readMenu(process.env.TEST_SESSION)).status(),409);
  assert.equal((await readMenu(session,'live')).status(),409);
  assert.equal((await catalog.json()).commands.find(c => c.name === 'web-clock')?.usage, '<action>');
  await page.getByText('/web-clock <action>', {exact:true}).waitFor();
  await page.locator('.slash-row').filter({hasText:'Web clock fixture'}).click();
  await input.fill('/web-clock idle');
  await expectClaim(session,'/web-clock idle');
  const idleSent = page.waitForRequest(req => req.url().endsWith('/live/plugin-commands') && req.method() === 'POST');
  await input.press('Enter');
  const idleCall = (await idleSent).postDataJSON();
  assert.ok(idleCall.menu_id);
  await page.getByText('clock-result idle', {exact:true}).waitFor();
  assert.equal((await readMenu(session)).status(),409);
  assert.equal(await requests(), beforeMenu, 'idle command must not submit a turn');
  assert.equal((await page.request.post(url.origin + '/live/plugin-commands', {data:idleCall})).status(), 409);
  const unattended = await page.request.post(url.origin + '/chat/plugin-command-menu', {data:{session_id:session, approval_mode:'bypass'}});
  assert.equal(unattended.status(), 200);
  const menu = await unattended.json();
  const descriptor = menu.commands.find(c => c.name === 'web-clock');
  const followup = await page.request.post(url.origin + '/live/plugin-commands', {
    data:{...idleCall, interactive:false, instance:descriptor.instance, menu_id:menu.menu_id, args:' attempt-followup'},
  });
  assert.equal(followup.status(), 200, await followup.text());
  assert.equal(await requests(), beforeMenu, 'unattended followup requires explicit approval even in bypass mode');
  await page.route('**/chat/plugin-command-menu/answer', async route => {
    const original = route.request();
    const wrongSession = await page.request.post(original.url(), {
      data:{...original.postDataJSON(), session_id:process.env.TEST_SESSION},
    });
    assert.equal(wrongSession.status(), 409);
    const body = original.postDataJSON();
    if (body.question) {
      const {question, ...identity} = body;
      const wrongKind = await page.request.post(original.url(), {data:{...identity, allow:true}});
      assert.equal(wrongKind.status(), 409);
      const wrongId = await page.request.post(original.url(), {data:{...identity, question:{...question, request_id:question.request_id+1}}});
      assert.equal(wrongId.status(), 409);
    }
    await route.continue();
  });
  for (const skip of [false,true]) {
    await input.fill('/web-clock');
    await page.locator('.slash-row').filter({hasText:'Web clock fixture'}).click();
    await input.fill('/web-clock direct');
    await input.press('Enter');
    const card = page.locator('.interaction-dock-card').filter({hasText:'Shown by the DSH plugin'});
    await card.waitFor();
    assert.equal(await page.locator('iframe[title="Clock input"]').count(),0, 'native interaction owns the composer');
    if (skip) await card.getByRole('button',{name:'Skip',exact:true}).click();
    else {
      await card.getByRole('radio',{name:'Amber',exact:true}).check();
      await card.getByRole('button',{name:'Submit',exact:true}).click();
    }
    await page.getByText(skip ? 'direct error ASK_CANCELLED' : 'direct reply [{"id":"project-label","selected":["Amber"]}]', {exact:true}).waitFor();
    assert.equal(await requests(), beforeMenu, 'a direct DSH question must not call a model');
  }
  await input.fill('/web-clock');
  await page.locator('.slash-row').filter({hasText:'Web clock fixture'}).click();
  await input.fill('/web-clock direct-abort');
  await input.press('Enter');
  await page.getByText('direct error ASK_ABORTED',{exact:true}).waitFor();
  assert.equal(await page.locator('.interaction-dock-card').filter({hasText:'Shown by the DSH plugin'}).count(), 0);
  assert.equal(await requests(), beforeMenu);
  for (const decision of ['Deny', 'Cancel', 'Approve']) {
    await input.fill('/web-clock');
    await page.locator('.slash-row').filter({hasText:'Web clock fixture'}).click();
    await input.fill('/web-clock attempt-followup');
    await input.press('Enter');
    const button = page.getByRole('button', {name:decision,exact:true}).last();
    await button.waitFor();
    assert.equal(await requests(), beforeMenu, 'model was called before approval');
    if (decision === 'Cancel') {
      const close = page.waitForResponse(r => r.url().endsWith('/chat/plugin-command-menu') && r.request().method() === 'DELETE');
      await button.click();
      assert.equal((await close).status(), 204);
    } else {
      const answering = page.waitForResponse(r => r.url().endsWith('/chat/plugin-command-menu/answer'));
      await button.click();
      const answer = await answering;
      assert.equal(answer.status(), 200, await answer.text());
      const duplicate = await page.request.post(answer.url(), {data:answer.request().postDataJSON()});
      assert.equal(duplicate.status(), 409);
      await page.getByText('clock-result attempt-followup', {exact:true}).last().waitFor();
    }
    await button.waitFor({state:'hidden'});
    if (decision === 'Approve') {
      for (let i=0; await requests() === beforeMenu; i++) {
        assert.ok(i < 100, 'approved followup did not start'); await delay(50);
      }
      assert.equal(await requests(), beforeMenu + 'request\n');
      await page.getByText('requires approval', {exact:true}).last().waitFor();
    } else assert.equal(await requests(), beforeMenu);
  }
  for (const [command, skip] of [['question',false], ['batch-question',false], ['batch-question',true]]) {
    await input.fill('/web-clock');
    await page.locator('.slash-row').filter({hasText:'Web clock fixture'}).click();
    await input.fill('/web-clock ' + command);
    const commandStream = page.waitForResponse(response => response.url().endsWith('/live/plugin-commands') &&
      response.request().method() === 'POST' && response.request().postDataJSON()?.args?.trim() === command);
    await input.press('Enter');
    await page.getByRole('button', {name:'Approve',exact:true}).click();
    const card = page.locator('.interaction-dock-card').filter({hasText:'Which workspace label?'});
    await card.waitFor();
    if (!skip) {
      await card.locator('.user-input-textarea').fill('amber-fixture');
      if (command === 'batch-question') {
        await card.getByRole('button', {name:'→',exact:true}).click();
        await page.locator('.interaction-dock-card').filter({hasText:'Which region?'}).locator('textarea').fill('north-fixture');
      }
    }
    const answering = page.waitForResponse(r => r.url().endsWith('/chat/plugin-command-menu/answer'));
    await page.getByRole('button', {name:skip ? 'Skip' : 'Submit',exact:true}).click();
    const answer = await answering;
    assert.equal(answer.status(), 200, await answer.text());
    assert.equal((await page.request.post(answer.url(), {data:answer.request().postDataJSON()})).status(), 409);
    assert.equal(await (await commandStream).finished(),null);
    await page.getByText('clock-result ' + command, {exact:true}).last().waitFor();
    const expected = skip ? /No answer was provided/ : command === 'question' ? /amber-fixture/ : /amber-fixture[\s\S]*north-fixture/;
    for (let i=0; ; i++) {
      const result = await readFile(join(process.env.TEST_DIR,'question-result'),'utf8');
      if (expected.test(result)) break;
      assert.ok(i < 100, `expected ${expected} for ${command}, skip=${skip}, received ${JSON.stringify(result)}`);
      await delay(50);
    }
  }
  let oldDecision;
  for (const [decision, outcome] of [['Deny','rejected'], ['Withdraw','cancelled'], ['Approve','allowed-once']]) {
    await page.locator('.input-turn-controls .btn-send[aria-label="Send"]').waitFor();
    await input.fill('direct-permission-fixture ' + decision.toLowerCase());
    await page.getByRole('button',{name:'Send',exact:true}).click();
    const card = page.locator('.interaction-dock-card').filter({hasText:'Allow the fixture action?'});
    await card.waitFor();
    if (oldDecision) {
      const stale = await page.request.post(url.origin + '/chat/permission',{data:oldDecision});
      assert.equal((await stale.json()).success,false);
    }
    if (decision !== 'Withdraw') {
      const sending = page.waitForRequest(r => r.url().endsWith('/chat/permission') && r.method() === 'POST');
      await card.getByRole('button',{name:decision,exact:true}).click();
      oldDecision = (await sending).postDataJSON();
    }
    await card.waitFor({state:'hidden'});
    await page.getByText('Plugin decision: ' + outcome,{exact:true}).last().waitFor();
  }
  await input.fill('/web-clock');
  await page.locator('.slash-row').filter({hasText:'Web clock fixture'}).waitFor();
  await input.fill('hold-command-test');
  await Promise.all([page.waitForRequest(r => new URL(r.url()).pathname === '/chat' && r.method() === 'POST'), input.press('Enter')]);
  for (let tries = 0; ; tries++) {
    if (await access(join(process.env.TEST_DIR, 'provider-waiting')).then(() => true, () => false)) break;
    assert.ok(tries < 300, 'standalone model request did not start');
    await delay(50);
  }
  assert.ok((await discover(session)).includes('web-clock'), 'active standalone runtime must publish its browser module');
  const runningDock = page.frameLocator('iframe[title="Clock input"]').locator('output[data-running="true"]');
  await runningDock.waitFor();
  await input.fill('queued dock fixture');
  await input.press('Enter');
  const queuedDock = page.frameLocator('iframe[title="Clock input"]').locator('output[data-queue*="queued dock fixture"]');
  const [queuedMessage] = JSON.parse(await queuedDock.getAttribute('data-queue'));
  assert.match(queuedMessage.id,/^web-queue-[0-9]+$/);
  assert.deepEqual(queuedMessage,{id:queuedMessage.id,role:'user',source:{kind:'user'},content:[{type:'text',text:'queued dock fixture'}]});
  await page.locator('.queued-remove').click();
  await page.frameLocator('iframe[title="Clock input"]').locator('output[data-queue="[]"][data-running="true"]').waitFor();
  await input.fill('/web-clock');
  await page.locator('.slash-row').filter({hasText:'Web clock fixture'}).click();
  await input.fill('/web-clock standalone');
  const sent = page.waitForRequest(req => req.url().endsWith('/live/plugin-commands') && req.method() === 'POST');
  await input.press('Enter');
  const call = (await sent).postDataJSON();
  assert.equal(call.session_id, session);
  assert.equal(call.target, 'chat');
  await page.getByText('clock-result standalone', {exact:true}).waitFor();
  const wrongTarget = await page.request.post(url.origin + '/live/plugin-commands', {
    data: {...call, target:'live', session_id:process.env.TEST_SESSION},
  });
  assert.equal(wrongTarget.status(), 409);
  await writeFile(join(process.env.TEST_DIR, 'provider-release'), '');
  await page.getByText('model finished', {exact:true}).last().waitFor();
  for (let tries = 0; ; tries++) {
    const active = await (await page.request.get(url.origin + '/chat/active')).json();
    if (!JSON.stringify(active).includes(session)) break;
    assert.ok(tries < 200, 'standalone turn did not finish');
    await delay(50);
  }
  assert.equal((await page.request.post(url.origin + '/live/plugin-commands', {data:call})).status(), 409);
  const beforeSwitch = await requests();
  await input.fill('/web-clock');
  await page.locator('.slash-row').filter({hasText:'Web clock fixture'}).click();
  await input.fill('/web-clock attempt-followup');
  await input.press('Enter');
  await page.getByRole('button', {name:'Approve',exact:true}).waitFor();
  url.search = new URLSearchParams({sync:'1',session:process.env.TEST_SESSION});
  await page.goto(url.href);
  await input.waitFor({state:'visible'});
  assert.equal(await page.getByRole('button', {name:'Approve',exact:true}).count(), 0);
  // A disconnected decision stream releases its original native session.
  let reopened;
  for (let i=0; i<50; i++) {
    reopened = await page.request.post(url.origin + '/chat/plugin-command-menu', {data:{session_id:session}});
    if (reopened.ok()) break;
    assert.equal(reopened.status(), 409);
    await delay(100);
  }
  assert.equal(reopened.status(), 200);
  await page.request.delete(url.origin + '/chat/plugin-command-menu', {data:{session_id:session, menu_id:(await reopened.json()).menu_id}});
  assert.equal(await requests(), beforeSwitch);
  console.log('TUI, synchronized browser and independent idle and active chat commands passed, including stale instance rejection.');
}
